#[derive(Debug, thiserror::Error)]
pub enum VelloBackendError {
    #[error("failed to create the wgpu surface: {0}")]
    CreateSurface(#[from] wgpu::CreateSurfaceError),
    #[error("no suitable wgpu adapter: {0}")]
    RequestAdapter(#[from] wgpu::RequestAdapterError),
    #[error("no GPU can draw this: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    NoDevice(Vec<crate::Rejected>),
    #[error("the surface reports no usable configuration")]
    UnsupportedSurface,
    #[error("the surface texture could not be acquired")]
    AcquireSurface,
    #[error("no frame has been rendered yet")]
    NoFrame,
    #[error("a frame was begun for a window whose surface the backend was not given")]
    UnknownWindow,
    #[error("reading pixels back failed: {0}")]
    Readback(String),
    #[error("the render plan cannot be run: {0}")]
    Plan(&'static str),
    #[error("vello: {0}")]
    Vello(#[from] vello::Error),
}
