//! Live miniatures for the picker: one capture session per source, through
//! the portal's own capture client, at a low rate. limen sends a frame
//! when the source changed, so an unchanged window costs nothing; each
//! frame is made small here and handed to the dialog, at most once per
//! `every`.
//!
//! limen captures at the source's full size (`ext-image-copy-capture-v1`
//! has no smaller frames), so a miniature costs one full-size shared
//! memory buffer per source while the picker is open.

use std::{
    os::fd::OwnedFd,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::{
    capture::{
        BufferMemory, BufferSpec, CaptureClient, FailReason, FrameResult, SessionEvent, memfd,
    },
    format::PixelFormat,
    image::RgbaImage,
    negotiate::Constraints,
    source::SourceInfo,
};

/// A miniature, for the source of this id.
pub struct Picture {
    pub id: String,
    pub image: RgbaImage,
}

/// The sessions; dropping it ends them.
pub struct Thumbs {
    stop: Arc<AtomicBool>,
    threads: Vec<(String, JoinHandle<()>)>,
}

enum Ev {
    Session(SessionEvent),
    Frame(FrameResult),
}

impl Thumbs {
    pub fn new() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            threads: Vec::new(),
        }
    }

    pub fn has(&self, id: &str) -> bool {
        self.threads.iter().any(|(i, _)| i == id)
    }

    /// Follows `source`: its miniatures, at most `max` big, go to `tx`, and
    /// a byte to `wake` after each.
    pub fn follow(
        &mut self,
        capture: &CaptureClient,
        source: SourceInfo,
        max: (u32, u32),
        every: Duration,
        tx: mpsc::Sender<Picture>,
        wake: Arc<OwnedFd>,
    ) {
        let stop = Arc::clone(&self.stop);
        let capture = capture.clone();
        let id = source.id.clone();
        let thread = std::thread::Builder::new()
            .name("thumbnail".into())
            .spawn(move || run(capture, source, max, every, tx, wake, stop))
            .expect("starting a thread");
        self.threads.push((id, thread));
    }
}

impl Default for Thumbs {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for (_, t) in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

struct Buffer {
    id: u64,
    fd: OwnedFd,
    size: (u32, u32),
    stride: u32,
    format: PixelFormat,
}

fn run(
    capture: CaptureClient,
    source: SourceInfo,
    max: (u32, u32),
    every: Duration,
    tx: mpsc::Sender<Picture>,
    wake: Arc<OwnedFd>,
    stop: Arc<AtomicBool>,
) {
    let (etx, erx) = mpsc::channel::<Ev>();
    let session_tx = etx.clone();
    let session = capture.open_session(&source, false, move |e| {
        let _ = session_tx.send(Ev::Session(e));
    });
    let mut buffer: Option<Buffer> = None;
    let mut in_flight = false;
    let mut pending: Option<Constraints> = None;
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        // Ask for the next frame when it may come.
        if !in_flight
            && let Some(b) = &buffer
            && Instant::now() >= next
        {
            let tx = etx.clone();
            capture.capture(session, b.id, move |r| {
                let _ = tx.send(Ev::Frame(r));
            });
            in_flight = true;
        }
        let wait = if in_flight || buffer.is_none() {
            Duration::from_millis(100)
        } else {
            next.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(100))
        };
        let event = match erx.recv_timeout(wait) {
            Ok(e) => e,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match event {
            Ev::Session(SessionEvent::Constraints(c)) => {
                // A buffer limen is copying into is never taken away: new
                // constraints wait for the frame to end.
                if in_flight {
                    pending = Some(c);
                } else if !replace(&capture, session, &mut buffer, c) {
                    break;
                }
            }
            Ev::Session(SessionEvent::Stopped) => break,
            Ev::Frame(FrameResult::Ready(_)) => {
                in_flight = false;
                next = Instant::now() + every;
                if let Some(c) = pending.take() {
                    if !replace(&capture, session, &mut buffer, c) {
                        break;
                    }
                    continue;
                }
                let Some(b) = &buffer else { continue };
                let mut data = vec![0u8; (b.stride * b.size.1) as usize];
                if rustix::io::pread(&b.fd, &mut data, 0).is_err() {
                    continue;
                }
                if let Ok(image) = RgbaImage::from_rows(b.format, &data, b.stride as usize, b.size)
                {
                    let small = image.fit_within(max);
                    if tx
                        .send(Picture {
                            id: source.id.clone(),
                            image: small,
                        })
                        .is_err()
                    {
                        break;
                    }
                    let _ = rustix::io::write(&*wake, &[1]);
                }
            }
            Ev::Frame(FrameResult::Failed(FailReason::Stopped)) => break,
            Ev::Frame(FrameResult::Failed(_)) => {
                // New constraints follow a `buffer_constraints`; other
                // failures are tried again later.
                in_flight = false;
                next = Instant::now() + every;
                if let Some(c) = pending.take()
                    && !replace(&capture, session, &mut buffer, c)
                {
                    break;
                }
            }
        }
    }
    capture.close_session(session);
}

/// A buffer for constraints `c` instead of the old one; false if there can
/// be none.
fn replace(
    capture: &CaptureClient,
    session: u64,
    buffer: &mut Option<Buffer>,
    c: Constraints,
) -> bool {
    let Some(format) = PixelFormat::ALL.into_iter().find(|f| c.shm.contains(f)) else {
        return false;
    };
    let (w, h) = c.size;
    if w == 0 || h == 0 {
        return true;
    }
    if let Some(old) = buffer.take() {
        capture.remove_buffer(session, old.id);
    }
    let stride = w * 4;
    let Ok(fd) = memfd(u64::from(stride * h)) else {
        return false;
    };
    let Ok(copy) = fd.try_clone() else {
        return false;
    };
    let id = capture.next_id();
    capture.add_buffer(
        session,
        id,
        BufferSpec {
            size: (w, h),
            format,
            memory: BufferMemory::Shm {
                fd: copy,
                offset: 0,
                stride,
                pool_size: stride * h,
            },
        },
    );
    *buffer = Some(Buffer {
        id,
        fd,
        size: (w, h),
        stride,
        format,
    });
    true
}
