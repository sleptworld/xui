//! How long the GPU spent on a frame, read back without waiting for it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

/// What a device needs to be timed. Asked for only to
/// tune damage, where the adapter has it.
/// Timestamps are written by passes, not between them: Apple GPUs sample
/// their counters at pass boundaries only.
pub(crate) const TIMER_FEATURES: wgpu::Features = wgpu::Features::TIMESTAMP_QUERY;

const WAITING: u8 = 0;
const READY: u8 = 1;
const FAILED: u8 = 2;
const BYTES: u64 = 16;

/// Times one frame at a time; a frame that starts while the last one's time
/// is still on its way back is not timed.
pub(crate) struct GpuTimer<M> {
    queries: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    readback: wgpu::Buffer,
    /// What the passes that take the time load.
    texel: wgpu::Texture,
    texel_view: wgpu::TextureView,
    period_ns: f64,
    /// What is being timed, and whether its time is back.
    pending: Option<(M, Arc<AtomicU8>)>,
}

impl<M> GpuTimer<M> {
    /// `None` where the device cannot time.
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(TIMER_FEATURES) {
            return None;
        }
        let buffer = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("xui-vello frame timer"),
                size: BYTES,
                usage,
                mapped_at_creation: false,
            })
        };
        let texel = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("xui-vello frame timer"),
            size: wgpu::Extent3d::default(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        Some(Self {
            texel_view: texel.create_view(&wgpu::TextureViewDescriptor::default()),
            texel,
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("xui-vello frame timer"),
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            }),
            resolved: buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            readback: buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
            period_ns: f64::from(queue.get_timestamp_period()),
            pending: None,
        })
    }

    pub(crate) fn idle(&self) -> bool {
        self.pending.is_none()
    }

    fn encoder(device: &wgpu::Device) -> wgpu::CommandEncoder {
        device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("xui-vello frame timer"),
        })
    }

    /// Writes the time into query `index`, once everything submitted so far
    /// that writes `frame` is done.
    ///
    /// A GPU runs passes that share nothing side by side, so a pass of its
    /// own would not wait for the frame. This one loads a texel just copied
    /// out of it. Nor can it do nothing: it would be dropped, and its query
    /// with it.
    fn mark(&self, encoder: &mut wgpu::CommandEncoder, frame: &wgpu::Texture, index: u32) {
        encoder.copy_texture_to_texture(
            frame.as_image_copy(),
            self.texel.as_image_copy(),
            wgpu::Extent3d::default(),
        );
        let (start, end) = match index {
            0 => (Some(0), None),
            _ => (None, Some(index)),
        };
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("xui-vello frame timer"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.texel_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                query_set: &self.queries,
                beginning_of_pass_write_index: start,
                end_of_pass_write_index: end,
            }),
            occlusion_query_set: None,
            multiview_mask: None,
        }));
    }

    /// Before the frame's first submission.
    pub(crate) fn begin(&self, device: &wgpu::Device, queue: &wgpu::Queue, frame: &wgpu::Texture) {
        let mut encoder = Self::encoder(device);
        self.mark(&mut encoder, frame, 0);
        queue.submit([encoder.finish()]);
    }

    /// After its last.
    pub(crate) fn end(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &wgpu::Texture,
        what: M,
    ) {
        let mut encoder = Self::encoder(device);
        self.mark(&mut encoder, frame, 1);
        encoder.resolve_query_set(&self.queries, 0..2, &self.resolved, 0);
        encoder.copy_buffer_to_buffer(&self.resolved, 0, &self.readback, 0, BYTES);
        queue.submit([encoder.finish()]);
        let state = Arc::new(AtomicU8::new(WAITING));
        let done = state.clone();
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let outcome = if result.is_ok() { READY } else { FAILED };
                done.store(outcome, Ordering::Release);
            });
        self.pending = Some((what, state));
    }

    /// The time of a frame that has come back, in microseconds.
    pub(crate) fn take(&mut self, device: &wgpu::Device) -> Option<(M, f64)> {
        self.pending.as_ref()?;
        let _ = device.poll(wgpu::PollType::Poll);
        let state = self.pending.as_ref()?.1.load(Ordering::Acquire);
        if state == WAITING {
            return None;
        }
        let (what, _) = self.pending.take()?;
        if state == FAILED {
            return None;
        }
        let ticks = self.readback.slice(..).get_mapped_range().ok().map(|view| {
            let word = |at: usize| u64::from_le_bytes(std::array::from_fn(|i| view[at + i]));
            [word(0), word(8)]
        });
        self.readback.unmap();
        let [start, end] = ticks?;
        // Some drivers leave a query at zero, or out of order.
        (start != 0 && end > start).then(|| (what, (end - start) as f64 * self.period_ns / 1000.0))
    }
}
