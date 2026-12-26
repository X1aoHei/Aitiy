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
}

/// Downscales a BGRA32 image by 2x using fast subsampling for low-latency LAN streaming.
pub fn downscale_bgra_half(src: &ScreenshotImage) -> ScreenshotImage {
    let dw = (src.width / 2).max(1);
    let dh = (src.height / 2).max(1);
    let mut out = vec![0u8; (dw as usize) * (dh as usize) * 4];
    let sw = src.width as usize;

    for y in 0..(dh as usize) {
        let sy = (y * 2).min((src.height - 1) as usize);
        for x in 0..(dw as usize) {
            let sx = (x * 2).min((src.width - 1) as usize);
            let s_idx = (sy * sw + sx) * 4;
            let d_idx = (y * (dw as usize) + x) * 4;
            out[d_idx..d_idx + 4].copy_from_slice(&src.bgra[s_idx..s_idx + 4]);
        }
    }
    ScreenshotImage::new(dw, dh, out)
}

/// Encodes a `ScreenshotImage` into a framed zlib-compressed packet.
pub fn encode_frame(img: &ScreenshotImage) -> Result<Vec<u8>, RemoteScreenError> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&img.bgra)?;
    let compressed = enc.finish()?;
    if compressed.len() > MAX_FRAME_PAYLOAD_BYTES {
        return Err(RemoteScreenError::FrameTooLarge(compressed.len()));
    }

    let mut packet = Vec::with_capacity(12 + compressed.len());
    packet.extend_from_slice(&FRAME_MAGIC);
    packet.extend_from_slice(&(img.width as u16).to_le_bytes());
    packet.extend_from_slice(&(img.height as u16).to_le_bytes());
    packet.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
    packet.extend_from_slice(&compressed);
    Ok(packet)
}

/// Reads and decodes one framed packet from a stream.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<ScreenshotImage, RemoteScreenError> {
    let mut header = [0u8; 12];
    reader.read_exact(&mut header)?;
    if header[0..4] != FRAME_MAGIC {
        return Err(RemoteScreenError::InvalidMagic);
    }
    let width = u16::from_le_bytes([header[4], header[5]]) as u32;
    let height = u16::from_le_bytes([header[6], header[7]]) as u32;
    let payload_len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
    if payload_len > MAX_FRAME_PAYLOAD_BYTES {
        return Err(RemoteScreenError::FrameTooLarge(payload_len));
    }

    let mut compressed = vec![0u8; payload_len];
    reader.read_exact(&mut compressed)?;

    let mut dec = ZlibDecoder::new(&compressed[..]);
    let mut bgra = Vec::with_capacity((width as usize) * (height as usize) * 4);
    dec.read_to_end(&mut bgra)?;

    if bgra.len() != (width as usize) * (height as usize) * 4 {
        return Err(RemoteScreenError::SizeMismatch);
    }
    Ok(ScreenshotImage::new(width, height, bgra))
}

/// Background LAN remote screen host server.
/// Never blocks the caller/UI thread on `stop()` or `Drop` (signals atomic stop and detaches).
pub struct RemoteScreenServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl RemoteScreenServer {
    pub fn start<F>(bind_addr: &str, capture_fn: F) -> Result<Self, RemoteScreenError>
    where
        F: Fn() -> Option<ScreenshotImage> + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(bind_addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let capture = Arc::new(capture_fn);
        let active_viewers = Arc::new(AtomicUsize::new(0));

        thread::spawn(move || {
            info!(%addr, "RemoteScreenServer listening");
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, peer)) => {
                        if active_viewers.load(Ordering::Relaxed) >= MAX_VIEWERS {
                            warn!(%peer, "RemoteScreen viewer limit reached, rejecting");
                            continue;
                        }
                        active_viewers.fetch_add(1, Ordering::Relaxed);
                        info!(%peer, "RemoteScreen viewer connected");
                        let _ = stream.set_nodelay(true);
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        let stop_client = Arc::clone(&stop_bg);
                        let cap_client = Arc::clone(&capture);
                        let viewers_counter = Arc::clone(&active_viewers);
                        thread::spawn(move || {
                            let mut last_hash: Option<u64> = None;
                            let mut idle_streak: u32 = 0;
                            while !stop_client.load(Ordering::Relaxed) {
                                if let Some(raw) = cap_client() {
                                    let scaled = downscale_bgra_half(&raw);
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
                                }
                                // Adaptive sleep: 80ms when active, 350ms when desktop is static
                                let sleep_ms = if idle_streak >= 5 { 350 } else { 80 };
                                thread::sleep(Duration::from_millis(sleep_ms));
                            }
                            viewers_counter.fetch_sub(1, Ordering::Relaxed);
                            info!(%peer, "RemoteScreen viewer disconnected");
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(80));
                    }
                    Err(e) => {
                        warn!(error = %e, "RemoteScreen accept error");
                        break;
                    }
                }
            }
            info!(%addr, "RemoteScreenServer stopped");
        });

        Ok(Self { addr, stop })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for RemoteScreenServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Non-blocking LAN remote screen viewer client.
/// Connects on a background thread (never stalls UI thread!) and tracks `frame_seq`
/// so the viewer only repaints when a new frame actually arrives.
pub struct RemoteScreenClient {
    latest_frame: Arc<Mutex<Option<ScreenshotImage>>>,
    frame_seq: Arc<AtomicU64>,
    status: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
}

impl RemoteScreenClient {
    pub fn connect_async(addr: String) -> Self {
        let latest_frame = Arc::new(Mutex::new(None));
        let frame_seq = Arc::new(AtomicU64::new(0));
        let status = Arc::new(Mutex::new(format!("正在连接 {addr}...")));
        let stop = Arc::new(AtomicBool::new(false));

        let frame_bg = Arc::clone(&latest_frame);
        let seq_bg = Arc::clone(&frame_seq);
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
            if let Ok(mut st) = status_bg.lock() {
                *st = "已连接，等待画面帧...".into();
            }

            while !stop_bg.load(Ordering::Relaxed) {
                match read_frame(&mut stream) {
                    Ok(img) => {
                        if let Ok(mut guard) = frame_bg.lock() {
                            *guard = Some(img);
                        }
                        seq_bg.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(RemoteScreenError::Io(ref e))
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        continue;
                    }
                    Err(_) => {
                        if let Ok(mut st) = status_bg.lock() {
                            *st = "远端连接已断开".into();
                        }
                        break;
                    }
                }
            }
        });

        Self {
            latest_frame,
            frame_seq,
            status,
            stop,
        }
    }

    pub fn frame_seq(&self) -> u64 {
        self.frame_seq.load(Ordering::Relaxed)
    }

    pub fn latest_frame(&self) -> Option<ScreenshotImage> {
        self.latest_frame.try_lock().ok().and_then(|g| g.clone())
    }

    pub fn status_text(&self) -> String {
        self.status
            .try_lock()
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
        assert_eq!(frame.width, 8);
        assert_eq!(frame.height, 6);
        assert!(client.frame_seq() >= 1);
    }
}
