//! What the D-Bus interfaces need from the screen, behind a trait so that
//! the D-Bus side is tested with a fake.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Context;
use futures_channel::oneshot;

use crate::{
    capture::CaptureClient,
    image::RgbaImage,
    source::{SourceInfo, cursor_modes, types},
    stream::{PipeWire, StreamRequest, StreamSettings, StreamStarted},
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
///
/// Neither connection is made at start: the Wayland one on the first
/// question about the screen, PipeWire on the first screen cast, so that
/// `Settings` (and, without PipeWire, `Screenshot`) work whatever else is
/// missing. A connection that died (limen or PipeWire restarted) is made
/// again on the next use; the streams it carried have ended by then, and
/// their sessions were closed.
pub struct LimenBackend {
    /// The Wayland socket; `None` is `$WAYLAND_DISPLAY`.
    socket: Option<std::path::PathBuf>,
    settings: StreamSettings,
    capture: Mutex<Option<CaptureClient>>,
    pipewire: Mutex<Option<PipeWire>>,
}

impl LimenBackend {
    pub fn new(socket: Option<std::path::PathBuf>, settings: StreamSettings) -> Self {
        Self {
            socket,
            settings,
            capture: Mutex::new(None),
            pipewire: Mutex::new(None),
        }
    }

    /// With a connection made already (tests).
    pub fn with_capture(capture: CaptureClient, settings: StreamSettings) -> Self {
        Self {
            socket: None,
            settings,
            capture: Mutex::new(Some(capture)),
            pipewire: Mutex::new(None),
        }
    }

    /// The connection to limen, made (again) if there is none that works.
    pub fn capture(&self) -> anyhow::Result<CaptureClient> {
        let mut slot = self.capture.lock().unwrap();
        if let Some(client) = slot.as_ref()
            && client.is_alive()
        {
            return Ok(client.clone());
        }
        if slot.take().is_some() {
            tracing::warn!("the connection to the compositor was lost; connecting again");
        }
        let client = CaptureClient::connect(self.socket.as_deref())
            .context("the compositor is not available")?;
        *slot = Some(client.clone());
        Ok(client)
    }

    /// The PipeWire daemon, connected (again) if there is no connection
    /// that works.
    pub fn pipewire(&self) -> anyhow::Result<PipeWire> {
        let mut slot = self.pipewire.lock().unwrap();
        if let Some(pw) = slot.as_ref()
            && pw.is_alive()
        {
            return Ok(pw.clone());
        }
        if slot.take().is_some() {
            tracing::warn!("PipeWire went away; connecting again");
        }
        let pw = PipeWire::start(self.settings).context("PipeWire is not available")?;
        tracing::info!("connected to PipeWire");
        *slot = Some(pw.clone());
        Ok(pw)
    }
}

impl Backend for LimenBackend {
    fn source_types(&self) -> u32 {
        types::MONITOR | types::WINDOW
    }

    fn cursor_modes(&self) -> u32 {
        cursor_modes::HIDDEN | cursor_modes::EMBEDDED | cursor_modes::METADATA
    }

    fn sources(&self) -> BoxFuture<anyhow::Result<Vec<SourceInfo>>> {
        let capture = self.capture();
        Box::pin(async move { capture?.sources().await })
    }

    fn start_stream(
        &self,
        source: SourceInfo,
        cursor_mode: u32,
        closed: Box<dyn FnOnce() + Send>,
    ) -> BoxFuture<anyhow::Result<(u64, StreamStarted)>> {
        let connections = self.capture().and_then(|c| Ok((c, self.pipewire()?)));
        let (capture, pipewire) = match connections {
            Ok(both) => both,
            Err(err) => return Box::pin(async move { Err(err) }),
        };
        let (tx, rx) = oneshot::channel();
        let id = pipewire.start_stream(StreamRequest {
            capture,
            source,
            paint_cursors: cursor_mode == cursor_modes::EMBEDDED,
            cursor_meta: cursor_mode == cursor_modes::METADATA,
            started: tx,
            closed,
        });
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
        // A stream of a PipeWire connection that died has ended with it.
        if let Some(pw) = self.pipewire.lock().unwrap().as_ref() {
            pw.stop_stream(id);
        }
    }

    fn screenshot(&self, source: SourceInfo) -> BoxFuture<anyhow::Result<RgbaImage>> {
        let capture = self.capture();
        Box::pin(async move {
            let capture = capture?;
            with_timeout(Duration::from_secs(10), capture.screenshot(&source, false)).await
        })
    }

    fn pointer_position(&self, source: SourceInfo) -> BoxFuture<Option<(i32, i32)>> {
        let capture = self.capture();
        Box::pin(async move {
            capture
                .ok()?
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
