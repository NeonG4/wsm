//! Screen and camera snapshots as JPEG, scaled down for phones.
//!
//! - Screen: GDI on Windows (all monitors), `screencapture` on macOS, `grim`/`import` on Linux.
//! - Camera: a dedicated thread owns the camera (Media Foundation / AVFoundation via nokhwa;
//!   `ffmpeg` on Linux). It opens on the first request and closes after a few idle seconds,
//!   so the camera light is only on while someone is watching.

use std::time::Duration;

use base64::Engine;
use wsm_protocol::CapturedImage;

const JPEG_QUALITY: u8 = 70;
/// Close the camera this long after the last frame was requested.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
const CAMERA_IDLE: Duration = Duration::from_secs(8);

pub fn to_wire(jpeg: Vec<u8>, width: u32, height: u32) -> CapturedImage {
    CapturedImage { jpeg_base64: base64::engine::general_purpose::STANDARD.encode(jpeg), width, height }
}

/// Box-filter downscale of a 4-bytes-per-pixel image so that width <= max_width.
#[cfg_attr(not(windows), allow(dead_code))]
fn downscale_4(src: &[u8], w: usize, h: usize, max_width: usize) -> (Vec<u8>, usize, usize) {
    if w <= max_width || max_width == 0 {
        return (src.to_vec(), w, h);
    }
    let factor = w.div_ceil(max_width);
    let (nw, nh) = (w / factor, h / factor);
    let mut out = vec![0u8; nw * nh * 4];
    let area = (factor * factor) as u32;
    for y in 0..nh {
        for x in 0..nw {
            let mut acc = [0u32; 4];
            for dy in 0..factor {
                let row = (y * factor + dy) * w;
                for dx in 0..factor {
                    let i = (row + x * factor + dx) * 4;
                    for c in 0..4 {
                        acc[c] += u32::from(src[i + c]);
                    }
                }
            }
            let o = (y * nw + x) * 4;
            for c in 0..4 {
                out[o + c] = (acc[c] / area) as u8;
            }
        }
    }
    (out, nw, nh)
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn encode(data: &[u8], w: usize, h: usize, color: jpeg_encoder::ColorType) -> Result<Vec<u8>, String> {
    if w == 0 || h == 0 || w > 65_535 || h > 65_535 {
        return Err("captured image has an unusable size".into());
    }
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY)
        .encode(data, w as u16, h as u16, color)
        .map_err(|e| format!("couldn't encode the image: {e}"))?;
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Screen
// ---------------------------------------------------------------------------------------------

/// Capture all screens. Blocking (tens of ms).
pub fn screen(max_width: u32) -> Result<CapturedImage, String> {
    imp_screen::capture(max_width.clamp(320, 3840))
}

#[cfg(windows)]
mod imp_screen {
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };

    use super::*;

    pub fn capture(max_width: u32) -> Result<CapturedImage, String> {
        // SAFETY: standard GDI screen grab; every handle created here is released below, and the
        // pixel buffer is exactly width*height*4 bytes as requested from GetDIBits.
        let (pixels, w, h) = unsafe {
            let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
            let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
            if w <= 0 || h <= 0 {
                return Err("no screen to capture (is anyone logged in?)".into());
            }
            let screen = GetDC(std::ptr::null_mut());
            let mem = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(mem, bmp);
            let ok = BitBlt(mem, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT) != 0;

            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut pixels = vec![0u8; (w * h * 4) as usize];
            let lines = GetDIBits(mem, bmp, 0, h as u32, pixels.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);

            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), screen);
            if !ok || lines == 0 {
                return Err("the screen couldn't be captured (it may be locked)".into());
            }
            (pixels, w as usize, h as usize)
        };
        let (scaled, sw, sh) = downscale_4(&pixels, w, h, max_width as usize);
        let jpeg = encode(&scaled, sw, sh, jpeg_encoder::ColorType::Bgra)?;
        Ok(to_wire(jpeg, sw as u32, sh as u32))
    }
}

#[cfg(target_os = "macos")]
mod imp_screen {
    use super::*;

    pub fn capture(max_width: u32) -> Result<CapturedImage, String> {
        let path = std::env::temp_dir().join(format!("wsm-screen-{}.jpg", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let shot = std::process::Command::new("screencapture").args(["-x", "-t", "jpg", &path_s]).status();
        if !shot.is_ok_and(|s| s.success()) {
            return Err("screencapture failed (allow Screen Recording for this app in System Settings → Privacy)".into());
        }
        let _ = std::process::Command::new("sips").args(["-Z", &max_width.to_string(), &path_s]).output();
        let jpeg = std::fs::read(&path).map_err(|e| e.to_string());
        let _ = std::fs::remove_file(&path);
        let jpeg = jpeg?;
        let (w, h) = jpeg_size(&jpeg).unwrap_or((0, 0));
        Ok(to_wire(jpeg, w, h))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp_screen {
    use super::*;

    pub fn capture(max_width: u32) -> Result<CapturedImage, String> {
        // Wayland (grim) first, then X11 (ImageMagick).
        let attempts: [(&str, Vec<String>); 2] = [
            ("grim", vec!["-t".into(), "jpeg".into(), "-".into()]),
            ("import", vec!["-window".into(), "root".into(), "-resize".into(), format!("{max_width}>"), "jpg:-".into()]),
        ];
        for (program, args) in attempts {
            if let Ok(out) = std::process::Command::new(program).args(&args).output()
                && out.status.success()
                && !out.stdout.is_empty()
            {
                let (w, h) = jpeg_size(&out.stdout).unwrap_or((0, 0));
                return Ok(to_wire(out.stdout, w, h));
            }
        }
        Err("no screenshot tool found (install grim on Wayland or ImageMagick on X11)".into())
    }
}

// ---------------------------------------------------------------------------------------------
// Around the pointer
// ---------------------------------------------------------------------------------------------

/// The screen in a square around the mouse pointer, and where the pointer is in it.
/// Blocking (a few ms on Windows; a subprocess elsewhere).
pub fn around_cursor(radius: u32, max_width: u32) -> Result<wsm_protocol::CursorShot, String> {
    let radius = radius.clamp(*wsm_protocol::CURSOR_RADIUS.start(), *wsm_protocol::CURSOR_RADIUS.end());
    imp_cursor::capture(radius as i32, max_width.clamp(120, 1200))
}

/// Pick the square to capture: centred on the pointer, slid back inside the screen at the edges.
/// Returns its left/top and the pointer's position in it as fractions.
#[cfg_attr(not(windows), allow(dead_code))]
fn region(cx: i32, cy: i32, radius: i32, screen: (i32, i32, i32, i32)) -> (i32, i32, i32, f32, f32) {
    let (sx, sy, sw, sh) = screen;
    let side = (2 * radius).min(sw).min(sh).max(1);
    let x0 = (cx - side / 2).clamp(sx, sx + sw - side);
    let y0 = (cy - side / 2).clamp(sy, sy + sh - side);
    let fx = ((cx - x0) as f32 / side as f32).clamp(0.0, 1.0);
    let fy = ((cy - y0) as f32 / side as f32).clamp(0.0, 1.0);
    (x0, y0, side, fx, fy)
}

#[cfg(windows)]
mod imp_cursor {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    use wsm_protocol::CursorShot;

    use super::*;

    pub fn capture(radius: i32, max_width: u32) -> Result<CursorShot, String> {
        // SAFETY: as in the full-screen grab: every GDI handle made here is released, and the
        // buffer is exactly side*side*4 bytes as requested from GetDIBits.
        let (pixels, side, fx, fy) = unsafe {
            let mut p = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut p) == 0 {
                return Err("couldn't find the pointer (is the screen locked?)".into());
            }
            let screen = (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            );
            if screen.2 <= 0 || screen.3 <= 0 {
                return Err("no screen to capture (is anyone logged in?)".into());
            }
            let (x0, y0, side, fx, fy) = region(p.x, p.y, radius, screen);
            let dc = GetDC(std::ptr::null_mut());
            let mem = CreateCompatibleDC(dc);
            let bmp = CreateCompatibleBitmap(dc, side, side);
            let old = SelectObject(mem, bmp);
            let ok = BitBlt(mem, 0, 0, side, side, dc, x0, y0, SRCCOPY | CAPTUREBLT) != 0;
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: side,
                biHeight: -side,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut pixels = vec![0u8; (side * side * 4) as usize];
            let lines = GetDIBits(mem, bmp, 0, side as u32, pixels.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), dc);
            if !ok || lines == 0 {
                return Err("the screen couldn't be captured (it may be locked)".into());
            }
            (pixels, side as usize, fx, fy)
        };
        let (scaled, w, h) = downscale_4(&pixels, side, side, max_width as usize);
        let jpeg = encode(&scaled, w, h, jpeg_encoder::ColorType::Bgra)?;
        Ok(CursorShot { image: to_wire(jpeg, w as u32, h as u32), x: fx, y: fy })
    }
}

#[cfg(not(windows))]
mod imp_cursor {
    use enigo::{Enigo, Mouse, Settings};
    use wsm_protocol::CursorShot;

    use super::*;

    pub fn capture(radius: i32, max_width: u32) -> Result<CursorShot, String> {
        let enigo = Enigo::new(&Settings::default()).map_err(|e| format!("can't find the pointer: {e}"))?;
        let (cx, cy) = enigo.location().map_err(|e| format!("can't find the pointer: {e}"))?;
        let (w, h) = enigo.main_display().map_err(|e| e.to_string())?;
        let (x0, y0, side, fx, fy) = region(cx, cy, radius, (0, 0, w, h));
        let jpeg = grab_region(x0, y0, side, max_width)?;
        let (iw, ih) = jpeg_size(&jpeg).unwrap_or((0, 0));
        Ok(CursorShot { image: to_wire(jpeg, iw, ih), x: fx, y: fy })
    }

    #[cfg(target_os = "macos")]
    fn grab_region(x: i32, y: i32, side: i32, max_width: u32) -> Result<Vec<u8>, String> {
        let path = std::env::temp_dir().join(format!("wsm-cursor-{}.jpg", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let rect = format!("-R{x},{y},{side},{side}");
        let shot = std::process::Command::new("screencapture").args(["-x", "-t", "jpg", &rect, &path_s]).status();
        if !shot.is_ok_and(|s| s.success()) {
            return Err("screencapture failed (allow Screen Recording for this app in System Settings → Privacy)".into());
        }
        let _ = std::process::Command::new("sips").args(["-Z", &max_width.to_string(), &path_s]).output();
        let jpeg = std::fs::read(&path).map_err(|e| e.to_string());
        let _ = std::fs::remove_file(&path);
        jpeg
    }

    #[cfg(not(target_os = "macos"))]
    fn grab_region(x: i32, y: i32, side: i32, max_width: u32) -> Result<Vec<u8>, String> {
        let attempts: [(&str, Vec<String>); 2] = [
            ("grim", vec!["-g".into(), format!("{x},{y} {side}x{side}"), "-t".into(), "jpeg".into(), "-".into()]),
            (
                "import",
                vec![
                    "-window".into(),
                    "root".into(),
                    "-crop".into(),
                    format!("{side}x{side}+{x}+{y}"),
                    "-resize".into(),
                    format!("{max_width}>"),
                    "jpg:-".into(),
                ],
            ),
        ];
        for (program, args) in attempts {
            if let Ok(out) = std::process::Command::new(program).args(&args).output()
                && out.status.success()
                && !out.stdout.is_empty()
            {
                return Ok(out.stdout);
            }
        }
        Err("no screenshot tool found (install grim on Wayland or ImageMagick on X11)".into())
    }
}

/// Width and height from a JPEG's SOF marker.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn jpeg_size(jpeg: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 9 < jpeg.len() {
        if jpeg[i] != 0xFF {
            return None;
        }
        let marker = jpeg[i + 1];
        let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let h = u16::from_be_bytes([jpeg[i + 5], jpeg[i + 6]]);
            let w = u16::from_be_bytes([jpeg[i + 7], jpeg[i + 8]]);
            return Some((u32::from(w), u32::from(h)));
        }
        i += 2 + len;
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Camera
// ---------------------------------------------------------------------------------------------

/// Owns the camera on its own thread (camera handles can't move between threads).
pub struct Camera {
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    tx: std::sync::Mutex<Option<std::sync::mpsc::Sender<CameraRequest>>>,
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
struct CameraRequest {
    max_width: u32,
    reply: std::sync::mpsc::Sender<Result<CapturedImage, String>>,
}

impl Camera {
    pub fn new() -> Self {
        Self { tx: std::sync::Mutex::new(None) }
    }

    /// One frame. Blocking; the first frame after the camera opens takes about a second.
    pub fn frame(&self, max_width: u32) -> Result<CapturedImage, String> {
        let max_width = max_width.clamp(320, 1920);
        #[cfg(any(windows, target_os = "macos"))]
        {
            let (reply, rx) = std::sync::mpsc::channel();
            let mut request = CameraRequest { max_width, reply };
            let mut guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
            // Start the camera thread if needed; if it has died, start a new one once.
            for _ in 0..2 {
                let tx = guard.get_or_insert_with(camera_thread::spawn);
                match tx.send(request) {
                    Ok(()) => {
                        drop(guard);
                        return rx
                            .recv_timeout(Duration::from_secs(15))
                            .map_err(|_| "the camera didn't answer".to_string())?;
                    }
                    Err(std::sync::mpsc::SendError(r)) => {
                        request = r;
                        *guard = None;
                    }
                }
            }
            Err("the camera thread couldn't be started".into())
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            linux_camera(max_width)
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod camera_thread {
    use nokhwa::pixel_format::RgbFormat;
    use nokhwa::utils::{CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType, Resolution};

    use super::*;

    /// Frames are thrown away for this long after opening so auto-exposure can settle.
    const WARMUP: Duration = Duration::from_millis(800);

    pub fn spawn() -> std::sync::mpsc::Sender<CameraRequest> {
        let (tx, rx) = std::sync::mpsc::channel::<CameraRequest>();
        std::thread::spawn(move || {
            let mut camera: Option<nokhwa::Camera> = None;
            loop {
                match rx.recv_timeout(CAMERA_IDLE) {
                    Ok(request) => {
                        let result = (|| {
                            if camera.is_none() {
                                camera = Some(open()?);
                                tracing::info!("camera opened");
                            }
                            let cam = camera.as_mut().expect("just opened");
                            grab(cam, request.max_width)
                        })();
                        if result.is_err() {
                            // Start fresh next time (camera unplugged, in use elsewhere…).
                            if let Some(mut c) = camera.take() {
                                let _ = c.stop_stream();
                            }
                        }
                        let _ = request.reply.send(result);
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(mut c) = camera.take() {
                            let _ = c.stop_stream();
                            tracing::info!("camera closed (idle)");
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            if let Some(mut c) = camera.take() {
                let _ = c.stop_stream();
            }
        });
        tx
    }

    fn open() -> Result<nokhwa::Camera, String> {
        // Cameras differ: many deliver JPEG, but some laptop sensors only offer raw NV12 or YUYV.
        // Try those at 720p in order, then whatever the camera does best.
        let mut requests: Vec<RequestedFormatType> = [FrameFormat::MJPEG, FrameFormat::NV12, FrameFormat::YUYV]
            .into_iter()
            .map(|f| RequestedFormatType::Closest(CameraFormat::new(Resolution::new(1280, 720), f, 30)))
            .collect();
        requests.push(RequestedFormatType::AbsoluteHighestFrameRate);

        let mut last_error = String::from("no camera found");
        let mut opened = None;
        for request in requests {
            let format = RequestedFormat::new::<RgbFormat>(request);
            match nokhwa::Camera::new(CameraIndex::Index(0), format) {
                Ok(mut cam) => match cam.open_stream() {
                    Ok(()) => {
                        opened = Some(cam);
                        break;
                    }
                    Err(e) => last_error = format!("couldn't start the camera ({e})"),
                },
                Err(e) => last_error = format!("no camera available ({e})"),
            }
        }
        let mut cam = opened.ok_or(last_error)?;
        let f = cam.camera_format();
        tracing::info!("camera format: {} {}x{}", f.format(), f.resolution().width(), f.resolution().height());
        let started = std::time::Instant::now();
        while started.elapsed() < WARMUP {
            if cam.frame().is_err() {
                break;
            }
        }
        Ok(cam)
    }

    fn grab(cam: &mut nokhwa::Camera, max_width: u32) -> Result<CapturedImage, String> {
        let frame = cam.frame().map_err(|e| format!("couldn't read a frame ({e})"))?;
        let res = frame.resolution();
        // Most webcams deliver JPEG already; pass it through when it's small enough.
        if frame.source_frame_format() == FrameFormat::MJPEG && res.width() <= max_width {
            return Ok(to_wire(frame.buffer().to_vec(), res.width(), res.height()));
        }
        let rgb = frame.decode_image::<RgbFormat>().map_err(|e| format!("couldn't decode the frame ({e})"))?;
        let (w, h) = (rgb.width() as usize, rgb.height() as usize);
        let raw = rgb.into_raw();
        // Downscale via the 4-channel path by padding to RGBA.
        let mut rgba = Vec::with_capacity(w * h * 4);
        let (pixels, _) = raw.as_chunks::<3>();
        for px in pixels {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        let (scaled, sw, sh) = downscale_4(&rgba, w, h, max_width as usize);
        let jpeg = encode(&scaled, sw, sh, jpeg_encoder::ColorType::Rgba)?;
        Ok(to_wire(jpeg, sw as u32, sh as u32))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn linux_camera(max_width: u32) -> Result<CapturedImage, String> {
    let out = std::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-f", "v4l2", "-i", "/dev/video0", "-frames:v", "1", "-vf"])
        .arg(format!("scale='min({max_width},iw)':-2"))
        .args(["-f", "mjpeg", "-"])
        .output()
        .map_err(|_| "ffmpeg isn't installed (needed for the camera on Linux)".to_string())?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(format!("couldn't read the camera: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let (w, h) = jpeg_size(&out.stdout).unwrap_or((0, 0));
    Ok(to_wire(out.stdout, w, h))
}

#[cfg(test)]
mod tests {

    #[test]
    fn region_follows_the_pointer_and_stays_on_screen() {
        // Middle of a 1920×1080 screen: centred.
        assert_eq!(region(960, 540, 100, (0, 0, 1920, 1080)), (860, 440, 200, 0.5, 0.5));
        // Top-left corner: slid back on screen, pointer near the picture's corner.
        let (x0, y0, side, fx, fy) = region(10, 20, 100, (0, 0, 1920, 1080));
        assert_eq!((x0, y0, side), (0, 0, 200));
        assert!((fx - 0.05).abs() < 1e-6 && (fy - 0.1).abs() < 1e-6);
        // A second monitor to the left (negative coordinates) and a huge radius.
        let (x0, _, side, _, _) = region(-500, 300, 5000, (-1920, 0, 3840, 1080));
        assert_eq!((x0, side), (-1040, 1080), "centred on the pointer, clipped to the screen height");
    }
    use super::*;

    #[test]
    fn downscale_averages_blocks() {
        // 4x2 image → max width 2 → 2x1, each pixel the average of a 2x2 block.
        let mut src = Vec::new();
        for v in [0u8, 100, 200, 50, 0, 100, 200, 50] {
            src.extend_from_slice(&[v, v, v, 255]);
        }
        let (out, w, h) = downscale_4(&src, 4, 2, 2);
        assert_eq!((w, h), (2, 1));
        assert_eq!(out[0], 50); // (0+100+0+100)/4
        assert_eq!(out[4], 125); // (200+50+200+50)/4
    }

    #[test]
    fn encoded_jpeg_reports_its_size() {
        let px = vec![128u8; 64 * 32 * 4];
        let jpeg = encode(&px, 64, 32, jpeg_encoder::ColorType::Bgra).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert_eq!(jpeg_size(&jpeg), Some((64, 32)));
    }

    /// Turns the camera on briefly: `cargo test -p wsm-agent camera_frame -- --ignored --nocapture`.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    #[ignore]
    fn camera_frame() {
        let img = Camera::new().frame(640).expect("a camera frame");
        let bytes = base64::engine::general_purpose::STANDARD.decode(&img.jpeg_base64).unwrap();
        println!("camera frame: {}x{}, {} bytes", img.width, img.height, bytes.len());
        assert_eq!(&bytes[..2], &[0xFF, 0xD8], "JPEG");
        assert!(img.width > 0 && img.width <= 640);
    }

    /// Diagnostic, run on demand: `cargo test -p wsm-agent list_cameras -- --ignored --nocapture`.
    /// Lists cameras and the formats they offer; doesn't start a stream.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    #[ignore]
    fn list_cameras() {
        use nokhwa::pixel_format::RgbFormat;
        use nokhwa::utils::{ApiBackend, RequestedFormat, RequestedFormatType};
        for cam in nokhwa::query(ApiBackend::Auto).unwrap() {
            println!("camera {}: {} ({})", cam.index(), cam.human_name(), cam.description());
            match nokhwa::Camera::new(cam.index().clone(), RequestedFormat::new::<RgbFormat>(RequestedFormatType::None)) {
                Ok(mut c) => {
                    let mut formats = c.compatible_camera_formats().unwrap_or_default();
                    formats.sort_by_key(|f| std::cmp::Reverse(f.resolution().width()));
                    for f in formats.iter().take(12) {
                        println!("   {} {}x{} @{}", f.format(), f.resolution().width(), f.resolution().height(), f.frame_rate());
                    }
                }
                Err(e) => println!("   can't open: {e}"),
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn screen_capture_produces_a_jpeg() {
        // Reads the screen (nothing is shown or changed). Skipped where there's no desktop.
        match screen(640) {
            Ok(img) => {
                assert!(img.width > 0 && img.width <= 640, "{}x{}", img.width, img.height);
                let bytes = base64::engine::general_purpose::STANDARD.decode(&img.jpeg_base64).unwrap();
                assert_eq!(&bytes[..2], &[0xFF, 0xD8]);
            }
            Err(e) => eprintln!("no desktop to capture here: {e}"),
        }
    }

    /// Saves a close-up around the pointer: `cargo test -p wsm-agent around_the_pointer -- --ignored --nocapture`
    #[test]
    #[ignore = "diagnostic; captures the real screen"]
    fn around_the_pointer() {
        let shot = around_cursor(150, 480).unwrap();
        println!("{}x{} pointer at {:.2},{:.2}", shot.image.width, shot.image.height, shot.x, shot.y);
        assert!(shot.image.width > 0 && (0.0..=1.0).contains(&shot.x));
    }
}
