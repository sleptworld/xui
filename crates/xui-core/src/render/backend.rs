use super::damage::DamagePolicy;
use super::{DrawPrimitive, FrameView, LayerStep, Primitive, TextPrimitive};
use xui_interface::{Bounds, NodeLifecycleEvent, Size, WindowId};

/// Draws frames from a zero-copy [`FrameView`]. One backend draws every window
/// of an app: each frame is for one window, named by [`Self::begin_frame`], and
/// goes to that window's surface, while shared GPU/font/image resources stay on
/// the backend.
pub trait RenderBackend<T> {
    type Error;

    /// How to coarsen the damage of `window`'s next frame, with areas in its
    /// logical pixels. Asked before each frame, so a backend may move it.
    fn damage_policy(&self, _window: WindowId) -> DamagePolicy {
        DamagePolicy::default()
    }

    /// Starts a frame of `window`, at `size` in logical pixels.
    fn begin_frame(&mut self, window: WindowId, size: Size<f32>) -> Result<(), Self::Error>;
    fn submit(&mut self, frame: &FrameView<'_>, text: &mut T) -> Result<(), Self::Error>;
    fn end_frame(&mut self) -> Result<(), Self::Error>;

    fn did_present(&self) -> bool {
        true
    }

    fn resize(&mut self, _window: WindowId, _size: Size<f32>) -> Result<(), Self::Error> {
        Ok(())
    }

    fn set_factor(&mut self, _window: WindowId, _factor: f32) -> Result<(), Self::Error> {
        Ok(())
    }

    /// `window` closed: let go of its surface and what was kept of its frames.
    fn remove_surface(&mut self, _window: WindowId) {}

    fn handle_node_lifecycle(&mut self, _event: &NodeLifecycleEvent) {}
}

pub trait RenderBackendExt<T>: RenderBackend<T> {}

/// Lightweight snapshot captured by [`MockRenderBackend`] for headless widget tests.
#[derive(Debug, Clone, Default)]
pub struct CapturedFrame {
    pub viewport: Bounds,
    pub primitives: Vec<Primitive>,
}

impl CapturedFrame {
    pub fn text_primitives(&self) -> impl Iterator<Item = &TextPrimitive> {
        self.primitives.iter().filter_map(|prim| match prim {
            Primitive::Text(text) => Some(text),
            _ => None,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct MockRenderBackend {
    pub frame_size: Option<Size<f32>>,
    pub frames: usize,
    pub last_frame: Option<CapturedFrame>,
    /// The window each frame was begun for, in order.
    pub windows: Vec<WindowId>,
    /// The windows [`RenderBackend::remove_surface`] was told closed.
    pub removed: Vec<WindowId>,
}

impl MockRenderBackend {
    /// How many frames were begun for `window`.
    pub fn frames_of(&self, window: WindowId) -> usize {
        self.windows
            .iter()
            .filter(|&&drawn| drawn == window)
            .count()
    }
}

impl<T> RenderBackend<T> for MockRenderBackend {
    type Error = core::convert::Infallible;

    fn begin_frame(&mut self, window: WindowId, size: Size<f32>) -> Result<(), Self::Error> {
        self.frame_size = Some(size);
        self.windows.push(window);
        Ok(())
    }

    fn submit(&mut self, frame: &FrameView<'_>, _text: &mut T) -> Result<(), Self::Error> {
        let mut primitives = Vec::new();
        for &layer_id in frame.layer_ids() {
            let cull = (layer_id == frame.root_layer_id()).then_some(frame.viewport());
            for step in frame.walk_layer(layer_id, cull) {
                if let LayerStep::Draw(draw) = step {
                    let cloned = match draw.primitive {
                        DrawPrimitive::Shape(s) => Primitive::Shape(*s),
                        DrawPrimitive::Vector(v) => Primitive::Vector(v.clone()),
                        DrawPrimitive::Image(i) => Primitive::Image(i.clone()),
                        DrawPrimitive::Text(t) => Primitive::Text(t.clone()),
                    };
                    primitives.push(cloned);
                }
            }
        }
        self.last_frame = Some(CapturedFrame {
            viewport: frame.viewport(),
            primitives,
        });
        Ok(())
    }

    fn end_frame(&mut self) -> Result<(), Self::Error> {
        self.frames += 1;
        Ok(())
    }

    fn remove_surface(&mut self, window: WindowId) {
        self.removed.push(window);
    }
}
