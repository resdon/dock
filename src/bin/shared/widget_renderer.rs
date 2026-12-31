use anyhow::{anyhow, Context, Result};
use std::thread::{self, JoinHandle};

pub(crate) struct RendererInit(JoinHandle<std::result::Result<wgpu_api::Renderer, String>>);

impl RendererInit {
    pub(crate) fn start() -> Result<Self> {
        let handle = thread::Builder::new()
            .name("dock-widget-renderer-init".to_owned())
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| format!("creating the renderer runtime: {error}"))?;
                runtime.block_on(wgpu_api::Renderer::new())
            })
            .context("starting GPU renderer initialization")?;
        Ok(Self(handle))
    }

    pub(crate) fn finish(self) -> Result<wgpu_api::Renderer> {
        self.0
            .join()
            .map_err(|_| anyhow!("GPU renderer initialization thread panicked"))?
            .map_err(|error| anyhow!("initializing GPU renderer: {error}"))
    }
}
