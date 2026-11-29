//! What the D-Bus interfaces need from the screen, behind a trait so that
//! the D-Bus side is tested with a fake.

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use futures_channel::oneshot;

use crate::{
    capture::CaptureClient,
    image::RgbaImage,
    source::{SourceInfo, cursor_modes, types},
    stream::{PipeWire, StreamRequest, StreamStarted},
};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The screen as the portal sees it.
pub trait Backend: Send + Sync + 'static {
    /// Source type bits this backend can share.
    fn source_types(&self) -> u32;
    /// Cursor mode bits this backend supports.
    fn cursor_modes(&self) -> u32;
    fn sources(&self) -> BoxFuture<anyhow::Result<Vec<SourceInfo>>>;
    /// Starts a PipeWire stream of `source`. `closed` is called if the
    /// stream ends by itself. Returns an id for [`Backend::stop_stream`].
    fn start_stream(
        &self,
        source: SourceInfo,
        cursor_mode: u32,
        closed: Box<dyn FnOnce() + Send>,
    ) -> BoxFuture<anyhow::Result<(u64, StreamStarted)>>;
    fn stop_stream(&self, id: u64);
    fn screenshot(&self, source: SourceInfo) -> BoxFuture<anyhow::Result<RgbaImage>>;
    /// The pointer's position over `source`, in its buffer's pixels.
    fn pointer_position(&self, source: SourceInfo) -> BoxFuture<Option<(i32, i32)>>;
}

/// limen through Wayland, PipeWire for the streams.
pub struct LimenBackend {
    pub capture: CaptureClient,
    pub pipewire: PipeWire,
}

impl Backend for LimenBackend {
    fn source_types(&self) -> u32 {
        types::MONITOR | types::WINDOW
    }

    fn cursor_modes(&self) -> u32 {
        // Metadata (the cursor as stream metadata) is not done yet.
        cursor_modes::HIDDEN | cursor_modes::EMBEDDED
    }

    fn sources(&self) -> BoxFuture<anyhow::Result<Vec<SourceInfo>>> {
        let capture = self.capture.clone();
        Box::pin(async move { capture.sources().await })
    }

    fn start_stream(
        &self,
        source: SourceInfo,
        cursor_mode: u32,
        closed: Box<dyn FnOnce() + Send>,
    ) -> BoxFuture<anyhow::Result<(u64, StreamStarted)>> {
        let (tx, rx) = oneshot::channel();
        let id = self.pipewire.start_stream(StreamRequest {
            source,
            paint_cursors: cursor_mode == cursor_modes::EMBEDDED,
            started: tx,
            closed,
        });
        let pipewire = self.pipewire.clone();
        Box::pin(async move {
            let started = with_timeout(Duration::from_secs(10), async {
                rx.await
                    .map_err(|_| anyhow::anyhow!("the PipeWire thread is gone"))?
                    .map_err(|e| anyhow::anyhow!(e))
            })
            .await;
            match started {
                Ok(s) => Ok((id, s)),
                Err(err) => {
                    pipewire.stop_stream(id);
                    Err(err)
                }
            }
        })
    }

    fn stop_stream(&self, id: u64) {
        self.pipewire.stop_stream(id);
    }

    fn screenshot(&self, source: SourceInfo) -> BoxFuture<anyhow::Result<RgbaImage>> {
        let capture = self.capture.clone();
        Box::pin(async move {
            with_timeout(Duration::from_secs(10), capture.screenshot(&source, false)).await
        })
    }

    fn pointer_position(&self, source: SourceInfo) -> BoxFuture<Option<(i32, i32)>> {
        let capture = self.capture.clone();
        Box::pin(async move {
            capture
                .pointer_position(&source, Duration::from_millis(500))
                .await
        })
    }
}

/// `future`, or an error after `limit`.
pub async fn with_timeout<T>(
    limit: Duration,
    future: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    futures_lite::future::or(future, async move {
        async_io::Timer::after(limit).await;
        Err(anyhow::anyhow!("timed out after {limit:?}"))
    })
    .await
}

impl<B: Backend> Backend for Arc<B> {
    fn source_types(&self) -> u32 {
        (**self).source_types()
    }
    fn cursor_modes(&self) -> u32 {
        (**self).cursor_modes()
    }
    fn sources(&self) -> BoxFuture<anyhow::Result<Vec<SourceInfo>>> {
        (**self).sources()
    }
    fn start_stream(
        &self,
        source: SourceInfo,
        cursor_mode: u32,
        closed: Box<dyn FnOnce() + Send>,
    ) -> BoxFuture<anyhow::Result<(u64, StreamStarted)>> {
        (**self).start_stream(source, cursor_mode, closed)
    }
    fn stop_stream(&self, id: u64) {
        (**self).stop_stream(id)
    }
    fn screenshot(&self, source: SourceInfo) -> BoxFuture<anyhow::Result<RgbaImage>> {
        (**self).screenshot(source)
    }
    fn pointer_position(&self, source: SourceInfo) -> BoxFuture<Option<(i32, i32)>> {
        (**self).pointer_position(source)
    }
}
