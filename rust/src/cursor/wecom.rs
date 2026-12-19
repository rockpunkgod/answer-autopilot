//! Background capture and input for the same HWND used by the Python reader.
use super::pixels::Pixels;
use std::{ptr, sync::Once, thread::sleep, time::Duration};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT},
    Graphics::{Dwm::DwmFlush, Gdi::*},
    Storage::Xps::PrintWindow,
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
        WindowsAndMessaging::*,
    },
};

pub type WindowId = isize;
type Result<T> = std::result::Result<T, &'static str>;

fn wait(ms: u64) {
    sleep(Duration::from_millis(ms));
}

pub fn physical_dpi() {
    static DPI: Once = Once::new();
    DPI.call_once(|| {
        // SAFETY: a documented predefined context and no output pointers.
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
    });
}

fn process_name(hwnd: HWND) -> String {
    let mut pid = 0;
    // SAFETY: the process handle is opened for a name query and closed on every successful open.
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return String::new();
        }
        let mut buffer = vec![0u16; 32768];
        let mut size = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut size);
        CloseHandle(process);
        if ok == 0 {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buffer[..size as usize]);
        path.rsplit('\\').next().unwrap_or_default().to_lowercase()
    }
}

#[derive(Default)]
struct Enumeration {
    popup_class: Option<&'static str>,
    windows: Vec<(i64, WindowId)>,
}

unsafe extern "system" fn visit(hwnd: HWND, context: LPARAM) -> i32 {
    // SAFETY: EnumWindows calls synchronously with the live Enumeration supplied below.
    let list = unsafe { &mut *(context as *mut Enumeration) };
    let mut name = [0u16; 256];
    if let Some(class) = list.popup_class {
        // SAFETY: name is a valid fixed-size output buffer, hwnd belongs to this callback.
        let len = unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            GetClassNameW(hwnd, name.as_mut_ptr(), 64)
        };
        if String::from_utf16_lossy(&name[..len as usize]) == class
            && process_name(hwnd) == "wxwork.exe"
        {
            list.windows.push((0, hwnd as WindowId));
        }
    } else {
        // SAFETY: all output storage is owned by this call.
        let len = unsafe { GetWindowTextW(hwnd, name.as_mut_ptr(), 256) };
        if String::from_utf16_lossy(&name[..len as usize]) == "企业微信"
            && unsafe { GetWindow(hwnd, GW_OWNER) }.is_null()
            && process_name(hwnd) == "wxwork.exe"
        {
            let mut rect = RECT::default();
            unsafe {
                GetWindowRect(hwnd, &mut rect);
            }
            list.windows.push((
                i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top),
                hwnd as WindowId,
            ));
        }
    }
    1
}

fn enumerate(popup_class: Option<&'static str>) -> Vec<(i64, WindowId)> {
    let mut list = Enumeration {
        popup_class,
        ..Default::default()
    };
    // SAFETY: the callback uses list only while this synchronous call is active.
    unsafe {
        EnumWindows(Some(visit), (&mut list as *mut Enumeration) as LPARAM);
    }
    list.windows
}

pub fn find_main_window() -> Result<WindowId> {
    enumerate(None)
        .into_iter()
        .max()
        .map(|(_, h)| h)
        .ok_or("WECOM_NOT_RUNNING")
}

pub fn preview_windows() -> Vec<WindowId> {
    enumerate(Some("ImagePreview"))
        .into_iter()
        .map(|(_, h)| h)
        .collect()
}

pub fn record_windows() -> Vec<WindowId> {
    enumerate(Some("ForwardMessageWnd"))
        .into_iter()
        .map(|(_, h)| h)
        .collect()
}

pub fn scroll_info(window: WindowId) -> Option<((i32, i32, u32), i32)> {
    let mut info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        ..SCROLLINFO::default()
    };
    // SAFETY: this query writes only to the initialized output structure.
    let ok = unsafe { GetScrollInfo(window as HWND, SB_VERT, &mut info) };
    (ok != 0
        && info.nPage > 0
        && i64::from(info.nPage) < i64::from(info.nMax) - i64::from(info.nMin) + 1)
        .then_some(((info.nMin, info.nMax, info.nPage), info.nPos))
}

pub fn close_window(window: WindowId) {
    // SAFETY: PostMessage validates the HWND and the integer WM_CLOSE has no pointer payload.
    unsafe {
        PostMessageW(window as HWND, WM_CLOSE, 0, 0);
    }
}

struct CaptureResources {
    hwnd: HWND,
    dc: HDC,
    memory: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}
impl CaptureResources {
    fn select_bitmap(&mut self) -> Result<()> {
        // SAFETY: both handles are owned by this capture and checked at allocation.
        self.previous = unsafe { SelectObject(self.memory, self.bitmap) };
        if self.previous.is_null() {
            return Err("CAPTURE_PIXELS_UNAVAILABLE");
        }
        Ok(())
    }

    fn deselect_bitmap(&mut self) -> Result<()> {
        // A failed restore leaves the bitmap selected. Keep the old handle
        // for Drop and never pass a selected bitmap to GetDIBits.
        if self.previous.is_null() {
            return Err("CAPTURE_PIXELS_UNAVAILABLE");
        }
        // SAFETY: previous is the object returned by the successful selection.
        let replaced = unsafe { SelectObject(self.memory, self.previous) };
        if replaced.is_null() {
            return Err("CAPTURE_PIXELS_UNAVAILABLE");
        }
        self.previous = ptr::null_mut();
        if replaced != self.bitmap {
            return Err("CAPTURE_PIXELS_UNAVAILABLE");
        }
        Ok(())
    }
}

impl Drop for CaptureResources {
    fn drop(&mut self) {
        if !self.previous.is_null() {
            let _ = self.deselect_bitmap();
        }
        // SAFETY: release the owned memory DC before the bitmap, even when
        // restoring its prior selection failed. The window DC is borrowed.
        unsafe {
            if !self.memory.is_null() {
                DeleteDC(self.memory);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.dc.is_null() {
                ReleaseDC(self.hwnd, self.dc);
            }
        }
    }
}

/// Nothing was clicked: the window is no longer the size the point was found at.
pub(super) const WINDOW_RESIZED: &str = "WECOM_WINDOW_RESIZED：企业微信窗口大小刚变过，重新定位后再点";

pub struct Frame {
    pub window: WindowId,
    pub pixels: Pixels,
}

mod read_watch;

pub struct Window {
    read_watch: Option<read_watch::ReadWatch>,
    cached: Option<WindowId>,
    owner: Option<(u32, u32)>,
    fixed: bool,
}

fn owner(id: WindowId) -> Option<(u32, u32)> {
    let mut pid = 0;
    // SAFETY: the query accepts a numeric HWND and writes to a live u32.
    let tid = unsafe { GetWindowThreadProcessId(id as HWND, &mut pid) };
    (tid != 0 && pid != 0).then_some((pid, tid))
}

impl Default for Window {
    fn default() -> Self {
        Self::new()
    }
}

impl Window {
    pub fn new() -> Self {
        physical_dpi();
        Self {
            cached: None,
            owner: None,
            fixed: false,
            read_watch: None,
        }
    }

    /// Bind to a particular window. Used for offscreen verification and explicit window capture.
    pub fn fixed(window: WindowId) -> Self {
        physical_dpi();
        Self {
            cached: Some(window),
            owner: owner(window),
            fixed: true,
            read_watch: None,
        }
    }

    // Only a fresh capture may discover a replacement window. An existing
    // frame, keystroke or click must stay with the window we inspected.
    fn bound(&self, expected: Option<WindowId>) -> Result<HWND> {
        let id = self.cached.ok_or("WECOM_NOT_RUNNING")?;
        if expected.is_some_and(|h| h != id) || self.owner.is_none() || owner(id) != self.owner {
            return Err("WECOM_NOT_RUNNING");
        }
        Ok(id as HWND)
    }

    fn handle(&mut self) -> Result<HWND> {
        if let Ok(hwnd) = self.bound(None) {
            return Ok(hwnd);
        }
        if self.fixed {
            return Err("WECOM_NOT_RUNNING");
        }
        let h = find_main_window()?;
        self.owner = Some(owner(h).ok_or("WECOM_NOT_RUNNING")?);
        self.cached = Some(h);
        Ok(h as HWND)
    }

    pub fn ensure_visible(&mut self) -> Result<WindowId> {
        self.allow_read_step()?;
        let hwnd = self.handle()?;
        // SAFETY: read-only queries and nonactivating restore on the selected window.
        unsafe {
            if IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                wait(800);
            }
        }
        self.bound(Some(hwnd as WindowId))?;
        Ok(hwnd as WindowId)
    }

    pub fn capture(&mut self) -> Result<Frame> {
        let id = self.ensure_visible()?;
        self.capture_bound(id)
    }

    pub fn recapture(&self, previous: &Frame) -> Result<Frame> {
        self.allow_read_step()?;
        self.capture_bound(previous.window)
    }

    /// Invalidate only the already bound client and its children, without
    /// activating the window or making a synchronous paint request.
    pub fn request_repaint(&self, previous: &Frame) -> Result<()> {
        let hwnd = self.bound(Some(previous.window))?;
        // SAFETY: bound() verifies the original, live HWND and its owner.
        // Never pass a null HWND (which would invalidate the desktop).
        if hwnd.is_null()
            || unsafe {
                RedrawWindow(
                    hwnd,
                    ptr::null(),
                    ptr::null_mut(),
                    RDW_INVALIDATE | RDW_ALLCHILDREN,
                )
            } == 0
        {
            return Err("WECOM_REPAINT_FAILED");
        }
        Ok(())
    }

    fn capture_bound(&self, id: WindowId) -> Result<Frame> {
        let hwnd = self.bound(Some(id))?;
        let mut rect = RECT::default();
        // SAFETY: all Win32 outputs point at initialized storage; the GDI handles are released by Drop.
        unsafe {
            if IsHungAppWindow(hwnd) != 0 {
                return Err("WECOM_NOT_RESPONDING");
            }
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return Err("WECOM_NOT_RUNNING");
            }
            let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
            if w < 300 || h < 300 {
                return Err("WECOM_WINDOW_TOO_SMALL");
            }
            let dc = GetWindowDC(hwnd);
            let mut res = CaptureResources {
                hwnd,
                dc,
                memory: ptr::null_mut(),
                bitmap: ptr::null_mut(),
                previous: ptr::null_mut(),
            };
            if dc.is_null() {
                return Err("PRINTWINDOW_FAILED");
            }
            res.memory = CreateCompatibleDC(dc);
            res.bitmap = CreateCompatibleBitmap(dc, w, h);
            if res.memory.is_null() || res.bitmap.is_null() {
                return Err("PRINTWINDOW_FAILED");
            }
            res.select_bitmap()?;
            DwmFlush();
            if PrintWindow(hwnd, res.memory, 2) == 0 {
                return Err("PRINTWINDOW_FAILED");
            }
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let size = (w as usize)
                .checked_mul(h as usize)
                .and_then(|s| s.checked_mul(4))
                .ok_or("CAPTURE_PIXELS_UNAVAILABLE")?;
            let mut dib = vec![0u8; size];
            res.deselect_bitmap()?;
            if GetDIBits(
                res.memory,
                res.bitmap,
                0,
                h as u32,
                dib.as_mut_ptr().cast(),
                &mut info,
                DIB_RGB_COLORS,
            ) != h
            {
                return Err("CAPTURE_PIXELS_UNAVAILABLE");
            }
            let mut client = RECT::default();
            if GetClientRect(hwnd, &mut client) == 0 || client.right <= 0 || client.bottom <= 0 {
                return Err("CAPTURE_PIXELS_UNAVAILABLE");
            }
            // The picture and the client size have to be of one and the same window size.
            let mut after = RECT::default();
            if GetWindowRect(hwnd, &mut after) == 0 {
                return Err("WECOM_NOT_RUNNING");
            }
            if (after.right - after.left, after.bottom - after.top) != (w, h) {
                return Err(WINDOW_RESIZED);
            }
            self.bound(Some(id))?;
            Ok(Frame {
                window: id,
                pixels: Pixels::from_bgrx(
                    &dib,
                    w as usize,
                    h as usize,
                    (client.right, client.bottom),
                )?,
            })
        }
    }

    fn post(&mut self, message: u32, wparam: usize, lparam: isize) -> Result<()> {
        let hwnd = self.bound(None)?;
        // SAFETY: all message parameters here are numeric and contain no pointers.
        if unsafe { PostMessageW(hwnd, message, wparam, lparam) } == 0 {
            Err("POST_MESSAGE_FAILED")
        } else {
            Ok(())
        }
    }

    /// A point found on `frame` is where it was only while the window keeps its size. Someone
    /// maximised the window between the capture and the click on "send": the click landed
    /// beside the button and the draft stayed in the editor (ticket 903).
    fn same_size(&self, frame: &Frame) -> Result<()> {
        let hwnd = self.bound(Some(frame.window))?;
        let mut client = RECT::default();
        // SAFETY: a read-only query on the bound window into initialized storage.
        if unsafe { GetClientRect(hwnd, &mut client) } == 0 {
            return Err("WECOM_NOT_RUNNING");
        }
        if frame.pixels.client() == (client.right, client.bottom) {
            Ok(())
        } else {
            Err(WINDOW_RESIZED)
        }
    }

    pub fn click(&mut self, frame: &Frame, point: (f64, f64), double: bool) -> Result<()> {
        self.allow_read_step()?;
        self.same_size(frame)?;
        let lp = frame.pixels.click_lparam(point);
        self.post(WM_MOUSEMOVE, 0, lp)?;
        wait(20);
        // Once down, always send the matching up before yielding.
        self.allow_read_step()?;
        self.same_size(frame)?;
        self.post(WM_LBUTTONDOWN, 1, lp)?;
        wait(30);
        self.post(WM_LBUTTONUP, 0, lp)?;
        if double {
            wait(50);
            self.allow_read_step()?;
            self.post(WM_LBUTTONDBLCLK, 1, lp)?;
            wait(30);
            self.post(WM_LBUTTONUP, 0, lp)?;
        }
        wait(250);
        Ok(())
    }

    pub fn type_text(&mut self, text: &str) -> Result<()> {
        self.allow_read_step()?;
        for (i, unit) in text
            .replace("\r\n", "\n")
            .replace('\n', "\u{2028}")
            .encode_utf16()
            .enumerate()
        {
            self.post(WM_CHAR, usize::from(unit), 1)?;
            if i % 32 == 31 {
                wait(10);
            }
        }
        wait(300);
        Ok(())
    }

    pub fn key(&mut self, name: &str, times: usize) -> Result<()> {
        self.allow_read_step()?;
        let code = match name {
            "enter" => 0x0d,
            "back" => 8,
            "delete" => 0x2e,
            "end" => 0x23,
            "home" => 0x24,
            "escape" => 0x1b,
            "down" => 0x28,
            _ => return Err("UNKNOWN_KEY"),
        };
        for i in 0..times {
            self.post(WM_KEYDOWN, code, 1)?;
            self.post(WM_KEYUP, code, 0xc0000001)?;
            if i % 25 == 24 {
                wait(10);
            }
        }
        wait(150);
        Ok(())
    }

    pub fn scroll(&mut self, frame: &Frame, point: (f64, f64), notches: i32) -> Result<bool> {
        self.scroll_batch(frame, point, notches, false)
    }

    pub(super) fn scroll_batch(
        &mut self,
        frame: &Frame,
        point: (f64, f64),
        notches: i32,
        stop_on_failure: bool,
    ) -> Result<bool> {
        let hwnd = self.bound(Some(frame.window))?;
        let mut pt = POINT {
            x: (point.0 * frame.pixels.scale_x) as i32,
            y: (point.1 * frame.pixels.scale_y) as i32,
        };
        // SAFETY: the point and per-message result live until the synchronous calls return.
        unsafe {
            if ClientToScreen(hwnd, &mut pt) == 0 {
                return Err("WECOM_NOT_RUNNING");
            }
        }
        let lp = (((pt.y as u32 & 0xffff) << 16) | (pt.x as u32 & 0xffff)) as isize;
        let wp = ((if notches > 0 { 120i32 } else { -120 }) as u32 & 0xffff) << 16;
        let all = wheel_steps(notches.unsigned_abs(), stop_on_failure, || {
            self.allow_read_step()?;
            self.bound(Some(frame.window))?;
            let mut result = 0;
            let sent = unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_MOUSEWHEEL,
                    wp as usize,
                    lp,
                    SMTO_ABORTIFHUNG,
                    1000,
                    &mut result,
                )
            } != 0;
            wait(50);
            Ok(sent)
        })?;
        wait(400);
        Ok(all)
    }
}

// Intake seeks recheck the viewport after each batch. A failed wheel
// cannot confirm the bottom and need not hold the window for 59 more
// timeouts. Other callers keep their original full-distance behaviour.
fn wheel_steps(
    count: u32,
    stop_on_failure: bool,
    mut send: impl FnMut() -> Result<bool>,
) -> Result<bool> {
    let mut all = true;
    for _ in 0..count {
        if !send()? {
            all = false;
            if stop_on_failure {
                break;
            }
        }
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_infra_039_rejects_unselected_capture_and_frees_bitmap_after_restore_failure() {
        let make = || {
            // SAFETY: use private memory DCs and tiny monochrome bitmaps.
            let resources = unsafe {
                CaptureResources {
                    hwnd: ptr::null_mut(),
                    dc: ptr::null_mut(),
                    memory: CreateCompatibleDC(ptr::null_mut()),
                    bitmap: CreateBitmap(16, 16, 1, 1, ptr::null()),
                    previous: ptr::null_mut(),
                }
            };
            assert!(!resources.memory.is_null() && !resources.bitmap.is_null());
            resources
        };
        let mut owner = make();
        owner.select_bitmap().unwrap();
        let mut capture = make();
        // A bitmap selected in a different DC cannot be selected again.
        let original = std::mem::replace(&mut capture.bitmap, owner.bitmap);
        let failed = capture.select_bitmap();
        capture.bitmap = original;
        assert_eq!(failed, Err("CAPTURE_PIXELS_UNAVAILABLE"));
        assert!(capture.previous.is_null());
        capture.select_bitmap().unwrap();
        capture.deselect_bitmap().unwrap();
        assert!(capture.previous.is_null());
        capture.select_bitmap().unwrap();
        capture.previous = owner.bitmap;
        assert_eq!(capture.deselect_bitmap(), Err("CAPTURE_PIXELS_UNAVAILABLE"));
        assert_eq!(capture.previous, owner.bitmap);
        // A type query can return OBJ_BITMAP even after deletion. Ask GDI
        // to fill a real BITMAP, checking both the positive and negative cases.
        let readable = |handle| {
            let mut info = BITMAP::default();
            // SAFETY: GDI validates the opaque handle. Storage fits a BITMAP.
            unsafe {
                GetObjectW(
                    handle,
                    std::mem::size_of::<BITMAP>() as i32,
                    (&raw mut info).cast(),
                ) != 0
            }
        };
        assert!(readable(original));
        drop(capture);
        assert!(!readable(original));
        assert!(readable(owner.bitmap));
        owner.deselect_bitmap().unwrap();
    }

    #[test]
    fn fs_read_102_stalled_intake_seek_yields_before_rechecking_the_viewport() {
        for (stop, fail_at, expected, ok) in [
            (true, 1, 1, false),
            (true, 8, 8, false),
            (true, 61, 60, true),
            (false, 1, 60, false),
            (false, 61, 60, true),
        ] {
            let mut calls = 0;
            let result = wheel_steps(60, stop, || {
                calls += 1;
                Ok(calls != fail_at)
            })
            .unwrap();
            assert_eq!((calls, result), (expected, ok));
        }
        for stop in [false, true] {
            let mut calls = 0;
            let result = wheel_steps(60, stop, || {
                calls += 1;
                Err("WECOM_NOT_RUNNING")
            });
            assert_eq!(result, Err("WECOM_NOT_RUNNING"));
            assert_eq!(calls, 1);
        }
    }
}
