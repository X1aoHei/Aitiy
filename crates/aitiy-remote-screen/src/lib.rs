use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use aitiy_screenshot::{quick_frame_hash, ScreenshotImage};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use thiserror::Error;
use tracing::{info, warn};

pub const DEFAULT_PORT: u16 = 19725;
pub const FRAME_MAGIC: [u8; 4] = *b"ATRS";
pub const MAX_FRAME_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_DECODED_FRAME_BYTES: usize = 64 * 1024 * 1024;
const MAX_VIEWERS: usize = 2;

#[derive(Debug, Error)]
pub enum RemoteScreenError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid frame magic")]
    InvalidMagic,
    #[error("frame payload too large: {0} bytes (max {MAX_FRAME_PAYLOAD_BYTES})")]
    FrameTooLarge(usize),
    #[error("decoded frame size mismatch")]
    SizeMismatch,
    #[error("stopped")]
    Stopped,
}

/// Downscales a raw BGRA32 slice by 2x using fast subsampling for low-latency LAN streaming,
/// avoiding cloning the full-resolution capture buffer before streaming.
pub fn downscale_bgra_half_slice(width: u32, height: u32, bgra: &[u8]) -> ScreenshotImage {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .unwrap_or(usize::MAX);
    if width == 0 || height == 0 || bgra.len() < expected {
        return ScreenshotImage::new(0, 0, Vec::new());
    }
    let dw = (width / 2).max(1);
    let dh = (height / 2).max(1);
    let mut out = vec![0u8; (dw as usize) * (dh as usize) * 4];
    let sw = width as usize;

    for y in 0..(dh as usize) {
        let sy = (y * 2).min((height - 1) as usize);
        for x in 0..(dw as usize) {
            let sx = (x * 2).min((width - 1) as usize);
            let s_idx = (sy * sw + sx) * 4;
            let d_idx = (y * (dw as usize) + x) * 4;
            out[d_idx..d_idx + 4].copy_from_slice(&bgra[s_idx..s_idx + 4]);
        }
    }
    ScreenshotImage::new(dw, dh, out)
}

/// Downscales a BGRA32 image by 2x using fast subsampling for low-latency LAN streaming.
pub fn downscale_bgra_half(src: &ScreenshotImage) -> ScreenshotImage {
    downscale_bgra_half_slice(src.width, src.height, &src.bgra)
}

/// Encodes a `ScreenshotImage` into a framed zlib-compressed packet.
pub fn encode_frame(img: &ScreenshotImage) -> Result<Vec<u8>, RemoteScreenError> {
    if img.width == 0 || img.height == 0 {
        return Err(RemoteScreenError::SizeMismatch);
    }
    let w_u16 = u16::try_from(img.width).map_err(|_| RemoteScreenError::SizeMismatch)?;
    let h_u16 = u16::try_from(img.height).map_err(|_| RemoteScreenError::SizeMismatch)?;
    let expected = (img.width as usize)
        .checked_mul(img.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(RemoteScreenError::SizeMismatch)?;
    if img.bgra.len() != expected || expected > MAX_DECODED_FRAME_BYTES {
        return Err(RemoteScreenError::SizeMismatch);
    }

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&img.bgra)?;
    let compressed = enc.finish()?;
    if compressed.len() > MAX_FRAME_PAYLOAD_BYTES {
        return Err(RemoteScreenError::FrameTooLarge(compressed.len()));
    }

    let mut packet = Vec::with_capacity(12 + compressed.len());
    packet.extend_from_slice(&FRAME_MAGIC);
    packet.extend_from_slice(&w_u16.to_le_bytes());
    packet.extend_from_slice(&h_u16.to_le_bytes());
    packet.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
    packet.extend_from_slice(&compressed);
    Ok(packet)
}

/// Reads exactly `buf.len()` bytes without losing partial framing across transient read timeouts.
fn read_exact_interruptible<R: Read>(
    reader: &mut R,
    buf: &mut [u8],
    stop: &AtomicBool,
) -> Result<(), RemoteScreenError> {
    let mut filled = 0usize;
    while filled < buf.len() {
        if stop.load(Ordering::Relaxed) {
            return Err(RemoteScreenError::Stopped);
        }
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(RemoteScreenError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "peer closed stream",
                )));
            }
            Ok(n) => filled += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(e) => return Err(RemoteScreenError::Io(e)),
        }
    }
    Ok(())
}

/// Reads and decodes one framed packet from a stream (interruptible by `stop`).
pub fn read_frame_interruptible<R: Read>(
    reader: &mut R,
    stop: &AtomicBool,
) -> Result<ScreenshotImage, RemoteScreenError> {
    let mut header = [0u8; 12];
    read_exact_interruptible(reader, &mut header, stop)?;
    if header[0..4] != FRAME_MAGIC {
        return Err(RemoteScreenError::InvalidMagic);
    }
    let width = u16::from_le_bytes([header[4], header[5]]) as u32;
    let height = u16::from_le_bytes([header[6], header[7]]) as u32;
    let payload_len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
    if width == 0 || height == 0 {
        return Err(RemoteScreenError::SizeMismatch);
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(RemoteScreenError::SizeMismatch)?;
    if expected > MAX_DECODED_FRAME_BYTES {
        return Err(RemoteScreenError::FrameTooLarge(expected));
    }
    if payload_len > MAX_FRAME_PAYLOAD_BYTES {
        return Err(RemoteScreenError::FrameTooLarge(payload_len));
    }

    let mut compressed = vec![0u8; payload_len];
    read_exact_interruptible(reader, &mut compressed, stop)?;

    let dec = ZlibDecoder::new(&compressed[..]);
    let mut bgra = Vec::with_capacity(expected.min(4 * 1024 * 1024));
    // Hard cap decompression to `expected + 1` bytes to defeat zlib decompression bombs
    dec.take((expected as u64) + 1).read_to_end(&mut bgra)?;

    if bgra.len() != expected {
        return Err(RemoteScreenError::SizeMismatch);
    }
    Ok(ScreenshotImage::new(width, height, bgra))
}

/// Reads and decodes one framed packet from a stream.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<ScreenshotImage, RemoteScreenError> {
    let never_stop = AtomicBool::new(false);
    read_frame_interruptible(reader, &never_stop)
}

struct ViewerSlotGuard(Arc<AtomicUsize>);

impl Drop for ViewerSlotGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn is_peer_closed(stream: &TcpStream) -> bool {
    let _ = stream.set_nonblocking(true);
    let mut probe = [0u8; 1];
    let closed = match stream.peek(&mut probe) {
        Ok(0) => true,
        Ok(_) => false,
        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => false,
        Err(_) => true,
    };
    let _ = stream.set_nonblocking(false);
    closed
}

/// Background LAN remote screen host server.
pub struct RemoteScreenServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    accept_handle: Option<thread::JoinHandle<()>>,
}

impl RemoteScreenServer {
    pub fn start<F>(bind_addr: &str, capture_fn: F) -> Result<Self, RemoteScreenError>
    where
        F: Fn() -> Option<ScreenshotImage> + Send + Sync + 'static,
    {
        Self::start_inner(bind_addr, false, capture_fn)
    }

    /// Starts a host server where `capture_fn` already returns half-resolution BGRA frames
    /// (e.g. via [`downscale_bgra_half_slice`]), avoiding cloning the full-resolution capture buffer.
    pub fn start_prescaled<F>(bind_addr: &str, capture_fn: F) -> Result<Self, RemoteScreenError>
    where
        F: Fn() -> Option<ScreenshotImage> + Send + Sync + 'static,
    {
        Self::start_inner(bind_addr, true, capture_fn)
    }

    fn start_inner<F>(
        bind_addr: &str,
        prescaled: bool,
        capture_fn: F,
    ) -> Result<Self, RemoteScreenError>
    where
        F: Fn() -> Option<ScreenshotImage> + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(bind_addr)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let capture = Arc::new(capture_fn);
        let active_viewers = Arc::new(AtomicUsize::new(0));

        let accept_handle = thread::spawn(move || {
            info!(%addr, "RemoteScreenServer listening");
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, peer)) => {
                        if stop_bg.load(Ordering::Acquire) {
                            break;
                        }
                        if active_viewers.load(Ordering::Acquire) >= MAX_VIEWERS {
                            warn!(%peer, "RemoteScreen viewer limit reached, rejecting");
                            continue;
                        }
                        active_viewers.fetch_add(1, Ordering::AcqRel);
                        let slot_guard = ViewerSlotGuard(Arc::clone(&active_viewers));
                        info!(%peer, "RemoteScreen viewer connected");
                        let _ = stream.set_nodelay(true);
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        let stop_client = Arc::clone(&stop_bg);
                        let cap_client = Arc::clone(&capture);
                        thread::spawn(move || {
                            let _guard = slot_guard;
                            let mut last_hash: Option<u64> = None;
                            let mut idle_streak: u32 = 0;
                            while !stop_client.load(Ordering::Relaxed) {
                                if idle_streak > 0 && idle_streak % 3 == 0 && is_peer_closed(&stream)
                                {
                                    break;
                                }
                                if let Some(raw) = cap_client() {
                                    let scaled = if prescaled {
                                        raw
                                    } else {
                                        downscale_bgra_half(&raw)
                                    };
                                    if scaled.width > 0 && scaled.height > 0 {
                                        let h = quick_frame_hash(&scaled.bgra);
                                        if last_hash != Some(h) {
                                            last_hash = Some(h);
                                            idle_streak = 0;
                                            match encode_frame(&scaled) {
                                                Ok(pkt) => {
                                                    if stream.write_all(&pkt).is_err() {
                                                        break;
                                                    }
                                                }
                                                Err(e) => {
                                                    warn!(error = %e, "RemoteScreen encode failed");
                                                    break;
                                                }
                                            }
                                        } else {
                                            idle_streak = idle_streak.saturating_add(1);
                                        }
                                    } else {
                                        idle_streak = idle_streak.saturating_add(1);
                                    }
                                } else {
                                    idle_streak = idle_streak.saturating_add(1);
                                }
                                // Adaptive sleep: 80ms when active, 350ms when desktop is static
                                let sleep_ms = if idle_streak >= 5 { 350 } else { 80 };
                                thread::sleep(Duration::from_millis(sleep_ms));
                            }
                            info!(%peer, "RemoteScreen viewer disconnected");
                        });
                    }
                    Err(e) => {
                        if !stop_bg.load(Ordering::Acquire) {
                            warn!(error = %e, "RemoteScreen accept error");
                        }
                        break;
                    }
                }
            }
            info!(%addr, "RemoteScreenServer stopped");
        });

        Ok(Self {
            addr,
            stop,
            accept_handle: Some(accept_handle),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake blocking `TcpListener::accept()` with a matching IPv4/IPv6 self-connect.
        let wake_addr = match self.addr {
            SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
                SocketAddr::from(([127, 0, 0, 1], v4.port()))
            }
            SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
                SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], v6.port()))
            }
            other => other,
        };
        let _ = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(100));
        if let Some(handle) = self.accept_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RemoteScreenServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Non-blocking LAN remote screen viewer client.
/// Connects on a background thread (never stalls UI thread!) and stores frames behind `Arc`
/// so painting never copies multi-MB BGRA buffers and keeps D2D texture cache pointers stable.
pub struct RemoteScreenClient {
    latest_frame: Arc<Mutex<Option<Arc<ScreenshotImage>>>>,
    frame_seq: Arc<AtomicU64>,
    connected: Arc<AtomicBool>,
    status: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
}

impl RemoteScreenClient {
    pub fn connect_async(addr: String) -> Self {
        let latest_frame = Arc::new(Mutex::new(None));
        let frame_seq = Arc::new(AtomicU64::new(0));
        let connected = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(format!("正在连接 {addr}...")));
        let stop = Arc::new(AtomicBool::new(false));

        let frame_bg = Arc::clone(&latest_frame);
        let seq_bg = Arc::clone(&frame_seq);
        let conn_bg = Arc::clone(&connected);
        let status_bg = Arc::clone(&status);
        let stop_bg = Arc::clone(&stop);

        thread::spawn(move || {
            let Ok(sock_addr) = addr.parse::<SocketAddr>() else {
                if let Ok(mut s) = status_bg.lock() {
                    *s = format!("无效地址: {addr}");
                }
                return;
            };
            let mut stream = match TcpStream::connect_timeout(&sock_addr, Duration::from_secs(3)) {
                Ok(s) => s,
                Err(e) => {
                    if let Ok(mut st) = status_bg.lock() {
                        *st = format!("连接失败: {e}");
                    }
                    return;
                }
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
            conn_bg.store(true, Ordering::Release);
            if let Ok(mut st) = status_bg.lock() {
                *st = "已连接，等待画面帧...".into();
            }

            while !stop_bg.load(Ordering::Relaxed) {
                match read_frame_interruptible(&mut stream, &stop_bg) {
                    Ok(img) => {
                        let new_arc = Arc::new(img);
                        let old = frame_bg.lock().ok().and_then(|mut g| g.replace(new_arc));
                        drop(old);
                        seq_bg.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(RemoteScreenError::Stopped) => break,
                    Err(_) => {
                        conn_bg.store(false, Ordering::Release);
                        if let Ok(mut st) = status_bg.lock() {
                            *st = "远端连接已断开".into();
                        }
                        break;
                    }
                }
            }
            conn_bg.store(false, Ordering::Release);
        });

        Self {
            latest_frame,
            frame_seq,
            connected,
            status,
            stop,
        }
    }

    pub fn frame_seq(&self) -> u64 {
        self.frame_seq.load(Ordering::Relaxed)
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    pub fn latest_frame(&self) -> Option<Arc<ScreenshotImage>> {
        self.latest_frame.lock().ok().and_then(|g| g.clone())
    }

    pub fn status_text(&self) -> String {
        self.status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "连接中...".into())
    }
}

impl Drop for RemoteScreenClient {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_and_decode_frame_roundtrip() {
        let img = ScreenshotImage::new(8, 6, vec![0x7F; 8 * 6 * 4]);
        let pkt = encode_frame(&img).unwrap();
        let mut cursor = std::io::Cursor::new(pkt);
        let decoded = read_frame(&mut cursor).unwrap();
        assert_eq!(decoded.width, 8);
        assert_eq!(decoded.height, 6);
        assert_eq!(decoded.bgra, img.bgra);
    }

    #[test]
    fn loopback_server_streams_frame_to_client() {
        let server = RemoteScreenServer::start("127.0.0.1:0", || {
            Some(ScreenshotImage::new(16, 12, vec![0xAA; 16 * 12 * 4]))
        })
        .unwrap();
        let addr = server.local_addr().to_string();
        let client = RemoteScreenClient::connect_async(addr);

        let mut received = None;
        for _ in 0..40 {
            if let Some(frame) = client.latest_frame() {
                received = Some(frame);
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let frame = received.expect("should receive frame over loopback TCP");
        assert!(frame.width == 8);
        assert!(frame.height == 6);
        assert!(client.frame_seq() >= 1);
    }

    #[test]
    fn read_frame_rejects_zero_dimensions_and_oversized_header() {
        // Zero width header
        let mut zero_hdr = Vec::new();
        zero_hdr.extend_from_slice(&FRAME_MAGIC);
        zero_hdr.extend_from_slice(&0u16.to_le_bytes());
        zero_hdr.extend_from_slice(&10u16.to_le_bytes());
        zero_hdr.extend_from_slice(&0u32.to_le_bytes());
        let mut cur = std::io::Cursor::new(zero_hdr);
        assert!(matches!(read_frame(&mut cur), Err(RemoteScreenError::SizeMismatch)));

        // 5000x5000 = 100 MB decoded > 64 MB cap
        let mut huge_hdr = Vec::new();
        huge_hdr.extend_from_slice(&FRAME_MAGIC);
        huge_hdr.extend_from_slice(&5000u16.to_le_bytes());
        huge_hdr.extend_from_slice(&5000u16.to_le_bytes());
        huge_hdr.extend_from_slice(&0u32.to_le_bytes());
        let mut cur2 = std::io::Cursor::new(huge_hdr);
        assert!(matches!(read_frame(&mut cur2), Err(RemoteScreenError::FrameTooLarge(_))));
    }
}
