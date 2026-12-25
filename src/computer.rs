use anyhow::{bail, Result};
use base64::Engine;
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Clone)]
pub struct WindowSummary {
    pub hwnd: isize,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub fn parse_vk_code(key: &str) -> Option<u16> {
    let k = key.trim().to_lowercase();
    let code = match k.as_str() {
        "ctrl" | "control" | "lctrl" => 0x11,
        "alt" | "menu" | "lalt" => 0x12,
        "shift" | "lshift" => 0x10,
        "win" | "super" | "meta" | "lwin" => 0x5B,
        "enter" | "return" => 0x0D,
        "esc" | "escape" => 0x1B,
        "tab" => 0x09,
        "space" => 0x20,
        "backspace" | "bs" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "capslock" => 0x14,
        "printscreen" | "prtsc" => 0x2C,
        "f1" => 0x70,
        "f2" => 0x71,
        "f3" => 0x72,
        "f4" => 0x73,
        "f5" => 0x74,
        "f6" => 0x75,
        "f7" => 0x76,
        "f8" => 0x77,
        "f9" => 0x78,
        "f10" => 0x79,
        "f11" => 0x7A,
        "f12" => 0x7B,
        _ => {
            let mut chars = k.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                match ch {
                    'a'..='z' => (ch as u8 - b'a' + 0x41) as u16,
                    '0'..='9' => ch as u16,
                    '-' => 0xBD,
                    '=' => 0xBB,
                    '[' => 0xDB,
                    ']' => 0xDD,
                    ';' => 0xBA,
                    '\'' => 0xDE,
                    ',' => 0xBC,
                    '.' => 0xBE,
                    '/' => 0xBF,
                    '\\' => 0xDC,
                    '`' => 0xC0,
                    _ => return None,
                }
            } else {
                return None;
            }
        }
    };
    Some(code)
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::mem::{size_of, zeroed};
    use std::ptr::null_mut;
    use winapi::shared::minwindef::{BOOL, LPARAM, TRUE};
    use winapi::shared::windef::{HWND, POINT, RECT};
    use winapi::um::wingdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits,
        SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
    };
    use winapi::um::winuser::{
        EnumWindows, GetCursorPos, GetDC, GetForegroundWindow, GetSystemMetrics, GetWindowRect,
        GetWindowTextLengthW, GetWindowTextW, IsWindowVisible, ReleaseDC, SendInput,
        SetCursorPos, SetForegroundWindow, ShowWindow, INPUT, INPUT_KEYBOARD, INPUT_MOUSE,
        KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, SM_CXSCREEN, SM_CYSCREEN, SW_RESTORE,
    };

    pub fn check_failsafe() -> Result<()> {
        unsafe {
            let mut pt: POINT = zeroed();
            if GetCursorPos(&mut pt) != 0 && pt.x <= 4 && pt.y <= 4 {
                bail!(
                    "Emergency kill-switch triggered: cursor is in top-left corner ({}, {}). Move cursor away to resume.",
                    pt.x,
                    pt.y
                );
            }
        }
        Ok(())
    }

    pub fn screen_info() -> Result<Value> {
        unsafe {
            let w = GetSystemMetrics(SM_CXSCREEN);
            let h = GetSystemMetrics(SM_CYSCREEN);
            let mut pt: POINT = zeroed();
            GetCursorPos(&mut pt);

            let fg = GetForegroundWindow();
            let fg_title = if !fg.is_null() {
                window_title(fg)
            } else {
                String::new()
            };
            let mut rect: RECT = zeroed();
            if !fg.is_null() {
                GetWindowRect(fg, &mut rect);
            }
            Ok(json!({
                "screen": { "width": w, "height": h },
                "cursor": { "x": pt.x, "y": pt.y },
                "active_window": {
                    "title": fg_title,
                    "x": rect.left,
                    "y": rect.top,
                    "width": rect.right - rect.left,
                    "height": rect.bottom - rect.top
                }
            }))
        }
    }

    unsafe fn window_title(hwnd: HWND) -> String {
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let copied = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1) };
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    }

    unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return TRUE;
        }
        let title = unsafe { window_title(hwnd) };
        if title.trim().is_empty() {
            return TRUE;
        }
        let mut rect: RECT = unsafe { zeroed() };
        unsafe { GetWindowRect(hwnd, &mut rect) };
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w <= 0 || h <= 0 {
            return TRUE;
        }
        let list = unsafe { &mut *(lparam as *mut Vec<WindowSummary>) };
        list.push(WindowSummary {
            hwnd: hwnd as isize,
            title,
            x: rect.left,
            y: rect.top,
            width: w,
            height: h,
        });
        TRUE
    }

    pub fn list_windows() -> Vec<WindowSummary> {
        let mut list: Vec<WindowSummary> = Vec::new();
        unsafe {
            EnumWindows(
                Some(enum_windows_cb),
                (&mut list as *mut Vec<WindowSummary>) as LPARAM,
            );
        }
        list
    }

    pub fn focus_window(title_contains: &str) -> Result<WindowSummary> {
        check_failsafe()?;
        let q = title_contains.trim().to_lowercase();
        let windows = list_windows();
        let target = windows
            .into_iter()
            .find(|w| w.title.to_lowercase().contains(&q))
            .ok_or_else(|| anyhow::anyhow!("No visible window matching '{title_contains}'"))?;

        unsafe {
            let hwnd = target.hwnd as HWND;
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
        Ok(target)
    }

    pub fn capture_screenshot(
        region: Option<(i32, i32, i32, i32)>,
    ) -> Result<(PathBuf, Vec<u8>, u32, u32)> {
        unsafe {
            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            let (x, y, w, h) = region.unwrap_or((0, 0, screen_w, screen_h));
            if w <= 0 || h <= 0 {
                bail!("Invalid screenshot dimensions: {w}x{h}");
            }

            let hdc_screen = GetDC(null_mut());
            if hdc_screen.is_null() {
                bail!("GetDC failed");
            }
            let hdc_mem = CreateCompatibleDC(hdc_screen);
            let hbm = CreateCompatibleBitmap(hdc_screen, w, h);
            if hdc_mem.is_null() || hbm.is_null() {
                if !hbm.is_null() {
                    DeleteObject(hbm as _);
                }
                if !hdc_mem.is_null() {
                    DeleteDC(hdc_mem);
                }
                ReleaseDC(null_mut(), hdc_screen);
                bail!("CreateCompatibleBitmap failed");
            }

            let old = SelectObject(hdc_mem, hbm as _);
            BitBlt(hdc_mem, 0, 0, w, h, hdc_screen, x, y, SRCCOPY);

            let mut bmi: BITMAPINFO = zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h; // top-down
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
            GetDIBits(
                hdc_mem,
                hbm,
                0,
                h as u32,
                bgra.as_mut_ptr() as *mut _,
                &mut bmi,
                DIB_RGB_COLORS,
            );

            SelectObject(hdc_mem, old);
            DeleteObject(hbm as _);
            DeleteDC(hdc_mem);
            ReleaseDC(null_mut(), hdc_screen);

            // Convert BGRA -> RGBA
            for px in bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 255;
            }

            let img = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
                w as u32,
                h as u32,
                bgra,
            )
            .ok_or_else(|| anyhow::anyhow!("Failed to build RGBA image buffer"))?;

            let dir = dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".conduit")
                .join("screenshots");
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!("shot-{}.png", uuid::Uuid::new_v4()));

            let mut png_bytes = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)?;
            std::fs::write(&path, &png_bytes)?;

            Ok((path, png_bytes, w as u32, h as u32))
        }
    }

    pub fn mouse_move(x: i32, y: i32) -> Result<()> {
        check_failsafe()?;
        unsafe {
            SetCursorPos(x, y);
        }
        Ok(())
    }

    fn send_mouse_flags(flags: u32, mouse_data: i32) {
        unsafe {
            let mut inp: INPUT = zeroed();
            inp.type_ = INPUT_MOUSE;
            *inp.u.mi_mut() = MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: mouse_data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            };
            SendInput(1, &mut inp, size_of::<INPUT>() as i32);
        }
    }

    pub fn mouse_click(x: Option<i32>, y: Option<i32>, button: &str, double: bool) -> Result<()> {
        check_failsafe()?;
        if let (Some(cx), Some(cy)) = (x, y) {
            mouse_move(cx, cy)?;
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (down, up) = match button.to_lowercase().as_str() {
            "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        };
        let clicks = if double { 2 } else { 1 };
        for i in 0..clicks {
            check_failsafe()?;
            send_mouse_flags(down, 0);
            std::thread::sleep(std::time::Duration::from_millis(20));
            send_mouse_flags(up, 0);
            if i + 1 < clicks {
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
        }
        Ok(())
    }

    pub fn mouse_drag(from_x: i32, from_y: i32, to_x: i32, to_y: i32) -> Result<()> {
        check_failsafe()?;
        mouse_move(from_x, from_y)?;
        std::thread::sleep(std::time::Duration::from_millis(30));
        send_mouse_flags(MOUSEEVENTF_LEFTDOWN, 0);
        let steps = 12;
        for s in 1..=steps {
            check_failsafe()?;
            let ix = from_x + (to_x - from_x) * s / steps;
            let iy = from_y + (to_y - from_y) * s / steps;
            unsafe {
                SetCursorPos(ix, iy);
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        send_mouse_flags(MOUSEEVENTF_LEFTUP, 0);
        Ok(())
    }

    pub fn mouse_scroll(delta: i32) -> Result<()> {
        check_failsafe()?;
        send_mouse_flags(MOUSEEVENTF_WHEEL, delta * 120);
        Ok(())
    }

    pub fn keyboard_type(text: &str) -> Result<()> {
        check_failsafe()?;
        for unit in text.encode_utf16() {
            check_failsafe()?;
            unsafe {
                let mut inputs: [INPUT; 2] = [zeroed(), zeroed()];
                inputs[0].type_ = INPUT_KEYBOARD;
                *inputs[0].u.ki_mut() = KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                };
                inputs[1].type_ = INPUT_KEYBOARD;
                *inputs[1].u.ki_mut() = KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                };
                SendInput(2, inputs.as_mut_ptr(), size_of::<INPUT>() as i32);
            }
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        Ok(())
    }

    pub fn keyboard_hotkey(keys: &[String]) -> Result<()> {
        check_failsafe()?;
        let mut vks = Vec::with_capacity(keys.len());
        for k in keys {
            let vk = parse_vk_code(k)
                .ok_or_else(|| anyhow::anyhow!("Unknown key name: '{k}'"))?;
            vks.push(vk);
        }
        unsafe {
            for &vk in &vks {
                let mut inp: INPUT = zeroed();
                inp.type_ = INPUT_KEYBOARD;
                *inp.u.ki_mut() = KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: 0,
                    time: 0,
                    dwExtraInfo: 0,
                };
                SendInput(1, &mut inp, size_of::<INPUT>() as i32);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            for &vk in vks.iter().rev() {
                let mut inp: INPUT = zeroed();
                inp.type_ = INPUT_KEYBOARD;
                *inp.u.ki_mut() = KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                };
                SendInput(1, &mut inp, size_of::<INPUT>() as i32);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod win {
    use super::*;
    pub fn screen_info() -> Result<Value> {
        bail!("Computer-use tools currently support Windows")
    }
    pub fn list_windows() -> Vec<WindowSummary> {
        Vec::new()
    }
    pub fn focus_window(_: &str) -> Result<WindowSummary> {
        bail!("Computer-use tools currently support Windows")
    }
    pub fn capture_screenshot(_: Option<(i32, i32, i32, i32)>) -> Result<(PathBuf, Vec<u8>, u32, u32)> {
        bail!("Computer-use tools currently support Windows")
    }
    pub fn mouse_move(_: i32, _: i32) -> Result<()> {
        bail!("Computer-use tools currently support Windows")
    }
    pub fn mouse_click(_: Option<i32>, _: Option<i32>, _: &str, _: bool) -> Result<()> {
        bail!("Computer-use tools currently support Windows")
    }
    pub fn mouse_drag(_: i32, _: i32, _: i32, _: i32) -> Result<()> {
        bail!("Computer-use tools currently support Windows")
    }
    pub fn mouse_scroll(_: i32) -> Result<()> {
        bail!("Computer-use tools currently support Windows")
    }
    pub fn keyboard_type(_: &str) -> Result<()> {
        bail!("Computer-use tools currently support Windows")
    }
    pub fn keyboard_hotkey(_: &[String]) -> Result<()> {
        bail!("Computer-use tools currently support Windows")
    }
}

pub fn tools_list_json() -> Value {
    json!({
        "tools": [
            {
                "name": "screen_info",
                "description": "Get primary screen dimensions, cursor coordinates, and active foreground window title/bounds.",
                "inputSchema": { "type": "object", "properties": {} }
            },
            {
                "name": "screenshot",
                "description": "Capture the Windows desktop (or optional region) as a PNG image and return both the image and saved file path.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "x": { "type": "integer" },
                        "y": { "type": "integer" },
                        "width": { "type": "integer" },
                        "height": { "type": "integer" }
                    }
                }
            },
            {
                "name": "list_windows",
                "description": "List all visible top-level windows with titles and bounding boxes.",
                "inputSchema": { "type": "object", "properties": {} }
            },
            {
                "name": "focus_window",
                "description": "Restore and focus a visible window whose title contains the given substring.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "title_contains": { "type": "string" } },
                    "required": ["title_contains"]
                }
            },
            {
                "name": "mouse_move",
                "description": "Move the mouse cursor to screen pixel coordinates (x, y).",
                "inputSchema": {
                    "type": "object",
                    "properties": { "x": { "type": "integer" }, "y": { "type": "integer" } },
                    "required": ["x", "y"]
                }
            },
            {
                "name": "mouse_click",
                "description": "Click the mouse (optionally moving to x, y first). Supports left, right, middle, and double-click.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "x": { "type": "integer" },
                        "y": { "type": "integer" },
                        "button": { "type": "string", "enum": ["left", "right", "middle"] },
                        "double": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "mouse_drag",
                "description": "Drag the left mouse button smoothly from (from_x, from_y) to (to_x, to_y).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "from_x": { "type": "integer" },
                        "from_y": { "type": "integer" },
                        "to_x": { "type": "integer" },
                        "to_y": { "type": "integer" }
                    },
                    "required": ["from_x", "from_y", "to_x", "to_y"]
                }
            },
            {
                "name": "mouse_scroll",
                "description": "Scroll the mouse wheel vertically (positive = up, negative = down).",
                "inputSchema": {
                    "type": "object",
                    "properties": { "delta": { "type": "integer" } },
                    "required": ["delta"]
                }
            },
            {
                "name": "keyboard_type",
                "description": "Type Unicode text at the current focus.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "text": { "type": "string" } },
                    "required": ["text"]
                }
            },
            {
                "name": "keyboard_hotkey",
                "description": "Press a key or key combination, e.g. [\"ctrl\", \"l\"] or [\"alt\", \"tab\"] or [\"enter\"].",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "keys": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["keys"]
                }
            },
            {
                "name": "launch_app",
                "description": "Launch an application, file, or URL on Windows (e.g. notepad, calc, https://example.com).",
                "inputSchema": {
                    "type": "object",
                    "properties": { "target": { "type": "string" } },
                    "required": ["target"]
                }
            }
        ]
    })
}

fn call_tool_sync(name: &str, args: &Value) -> Result<Value> {
    match name {
        "screen_info" => {
            let info = win::screen_info()?;
            Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&info)? }]
            }))
        }
        "screenshot" => {
            let region = match (
                args.get("x").and_then(|v| v.as_i64()),
                args.get("y").and_then(|v| v.as_i64()),
                args.get("width").and_then(|v| v.as_i64()),
                args.get("height").and_then(|v| v.as_i64()),
            ) {
                (Some(x), Some(y), Some(w), Some(h)) => Some((x as i32, y as i32, w as i32, h as i32)),
                _ => None,
            };
            let (path, png_bytes, w, h) = win::capture_screenshot(region)?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
            Ok(json!({
                "content": [
                    { "type": "text", "text": format!("Captured screenshot ({w}x{h}) saved to {}", path.display()) },
                    { "type": "image", "data": b64, "mimeType": "image/png" }
                ]
            }))
        }
        "list_windows" => {
            let wins: Vec<Value> = win::list_windows()
                .into_iter()
                .map(|w| {
                    json!({
                        "title": w.title,
                        "x": w.x,
                        "y": w.y,
                        "width": w.width,
                        "height": w.height
                    })
                })
                .collect();
            Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&wins)? }]
            }))
        }
        "focus_window" => {
            let q = args
                .get("title_contains")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let w = win::focus_window(q)?;
            Ok(json!({
                "content": [{ "type": "text", "text": format!("Focused '{}' ({}x{} at {},{})", w.title, w.width, w.height, w.x, w.y) }]
            }))
        }
        "mouse_move" => {
            let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            win::mouse_move(x, y)?;
            Ok(json!({ "content": [{ "type": "text", "text": format!("Moved mouse to ({x}, {y})") }] }))
        }
        "mouse_click" => {
            let x = args.get("x").and_then(|v| v.as_i64()).map(|n| n as i32);
            let y = args.get("y").and_then(|v| v.as_i64()).map(|n| n as i32);
            let button = args.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            let double = args.get("double").and_then(|v| v.as_bool()).unwrap_or(false);
            win::mouse_click(x, y, button, double)?;
            Ok(json!({
                "content": [{ "type": "text", "text": format!("Clicked {button} (double={double}) at ({x:?}, {y:?})") }]
            }))
        }
        "mouse_drag" => {
            let fx = args.get("from_x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let fy = args.get("from_y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let tx = args.get("to_x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let ty = args.get("to_y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            win::mouse_drag(fx, fy, tx, ty)?;
            Ok(json!({
                "content": [{ "type": "text", "text": format!("Dragged from ({fx},{fy}) to ({tx},{ty})") }]
            }))
        }
        "mouse_scroll" => {
            let delta = args.get("delta").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            win::mouse_scroll(delta)?;
            Ok(json!({ "content": [{ "type": "text", "text": format!("Scrolled {delta}") }] }))
        }
        "keyboard_type" => {
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            win::keyboard_type(text)?;
            Ok(json!({
                "content": [{ "type": "text", "text": format!("Typed {} character(s)", text.chars().count()) }]
            }))
        }
        "keyboard_hotkey" => {
            let keys: Vec<String> = args
                .get("keys")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            win::keyboard_hotkey(&keys)?;
            Ok(json!({
                "content": [{ "type": "text", "text": format!("Pressed hotkey {:?}", keys) }]
            }))
        }
        "launch_app" => {
            let target = args.get("target").and_then(|v| v.as_str()).unwrap_or("");
            if target.trim().is_empty() {
                bail!("target cannot be empty");
            }
            #[cfg(windows)]
            {
                std::process::Command::new("cmd")
                    .args(["/C", "start", "", target])
                    .spawn()?;
            }
            Ok(json!({ "content": [{ "type": "text", "text": format!("Launched '{target}'") }] }))
        }
        _ => bail!("Unknown tool: {name}"),
    }
}

pub fn handle_mcp_json_line(line: &str) -> Option<Value> {
    let req: Value = serde_json::from_str(line.trim()).ok()?;
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");

    // Notifications (no id) require no response.
    let id = id?;

    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "conduit-computer", "version": "0.1.0" }
            }
        }),
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": tools_list_json()
        }),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call_tool_sync(name, &args) {
                Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
                Err(e) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": e.to_string() }]
                    }
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    };

    Some(response)
}

pub async fn run_mcp_computer_server() -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let resp = tokio::task::spawn_blocking(move || handle_mcp_json_line(&line)).await?;
        if let Some(val) = resp {
            let mut out = serde_json::to_string(&val)?;
            out.push('\n');
            stdout.write_all(out.as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_initialize_and_tools_list_respond_cleanly() {
        let init = handle_mcp_json_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "conduit-computer");

        let tools = handle_mcp_json_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        let arr = tools["result"]["tools"].as_array().unwrap();
        assert!(arr.iter().any(|t| t["name"] == "screenshot"));
        assert!(arr.iter().any(|t| t["name"] == "mouse_click"));
        assert!(arr.iter().any(|t| t["name"] == "keyboard_hotkey"));
    }

    #[test]
    fn parses_hotkey_virtual_keys() {
        assert_eq!(parse_vk_code("ctrl"), Some(0x11));
        assert_eq!(parse_vk_code("alt"), Some(0x12));
        assert_eq!(parse_vk_code("a"), Some(0x41));
        assert_eq!(parse_vk_code("f5"), Some(0x74));
    }
}
