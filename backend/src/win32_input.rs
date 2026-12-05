//! Pure `windows-sys` (Win2000+/Win7 SP1 native) `SendInput` mouse & keyboard driver.
//! Completely replaces `enigo 0.6.1` with zero `windows` / `windows-core` / `combase.dll` imports.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Axis {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Click,
    Press,
    Release,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    Control,
    Shift,
    Alt,
    Meta,
    Return,
    Tab,
    Escape,
    Space,
    Backspace,
    Delete,
    LeftArrow,
    RightArrow,
    UpArrow,
    DownArrow,
    Home,
    End,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Unicode(char),
    Other(u32),
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Coordinate {
    Abs,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Settings;

pub(crate) struct DesktopInput;

impl DesktopInput {
    pub(crate) fn new(_settings: &Settings) -> Result<Self, String> {
        Ok(Self)
    }

    #[allow(dead_code)]
    pub(crate) fn move_mouse(&mut self, _x: i32, _y: i32, _coord: Coordinate) -> Result<(), String> {
        #[cfg(windows)]
        {
            if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(_x, _y) } == 0 {
                return Err(format!("SetCursorPos 失败：{}", std::io::Error::last_os_error()));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err("当前版本仅支持 Windows 输入".into())
        }
    }

    #[cfg(windows)]
    pub(crate) fn location(&self) -> Result<(i32, i32), String> {
        use windows_sys::Win32::{
            Foundation::POINT,
            UI::WindowsAndMessaging::GetCursorPos,
        };
        let mut pt = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut pt) } == 0 {
            return Err(format!("GetCursorPos 失败：{}", std::io::Error::last_os_error()));
        }
        Ok((pt.x, pt.y))
    }

    #[cfg(not(windows))]
    pub(crate) fn location(&self) -> Result<(i32, i32), String> {
        Err("当前版本仅支持 Windows 输入".into())
    }

    #[cfg(windows)]
    pub(crate) fn button(&mut self, button: Button, direction: Direction) -> Result<(), String> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            INPUT, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
            MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEINPUT,
        };
        let (down_flag, up_flag) = match button {
            Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        };
        let make = |flags: u32| -> INPUT {
            let mut input: INPUT = unsafe { std::mem::zeroed() };
            input.r#type = INPUT_MOUSE;
            input.Anonymous.mi = MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            };
            input
        };
        match direction {
            Direction::Press => send_inputs(&[make(down_flag)]),
            Direction::Release => send_inputs(&[make(up_flag)]),
            Direction::Click => send_inputs(&[make(down_flag), make(up_flag)]),
        }
    }

    #[cfg(not(windows))]
    pub(crate) fn button(&mut self, _button: Button, _direction: Direction) -> Result<(), String> {
        Err("当前版本仅支持 Windows 输入".into())
    }

    #[cfg(windows)]
    pub(crate) fn scroll(&mut self, length: i32, axis: Axis) -> Result<(), String> {
        use windows_sys::Win32::UI::{
            Input::KeyboardAndMouse::{
                INPUT, INPUT_MOUSE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_WHEEL, MOUSEINPUT,
            },
            WindowsAndMessaging::WHEEL_DELTA,
        };
        let (flags, data) = match axis {
            // Matches Enigo/Jianlai convention: positive delta scrolls down / right.
            Axis::Horizontal => (MOUSEEVENTF_HWHEEL, length.saturating_mul(WHEEL_DELTA as i32) as u32),
            Axis::Vertical => (MOUSEEVENTF_WHEEL, (-length).saturating_mul(WHEEL_DELTA as i32) as u32),
        };
        let mut input: INPUT = unsafe { std::mem::zeroed() };
        input.r#type = INPUT_MOUSE;
        input.Anonymous.mi = MOUSEINPUT {
            dx: 0,
            dy: 0,
            mouseData: data,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
        };
        send_inputs(&[input])
    }

    #[cfg(not(windows))]
    pub(crate) fn scroll(&mut self, _length: i32, _axis: Axis) -> Result<(), String> {
        Err("当前版本仅支持 Windows 输入".into())
    }

    #[cfg(windows)]
    pub(crate) fn key(&mut self, key: Key, direction: Direction) -> Result<(), String> {
        match key {
            Key::Unicode(ch) => send_unicode_char(ch, direction),
            other => {
                let vk = key_to_vk(other);
                send_vk(vk, direction)
            }
        }
    }

    #[cfg(not(windows))]
    pub(crate) fn key(&mut self, _key: Key, _direction: Direction) -> Result<(), String> {
        Err("当前版本仅支持 Windows 输入".into())
    }

    #[allow(dead_code)]
    #[cfg(windows)]
    pub(crate) fn text(&mut self, text: &str) -> Result<(), String> {
        for ch in text.chars() {
            match ch {
                '\n' => self.key(Key::Return, Direction::Click)?,
                '\r' => {}
                '\t' => self.key(Key::Tab, Direction::Click)?,
                _ => send_unicode_char(ch, Direction::Click)?,
            }
        }
        Ok(())
    }

    #[allow(dead_code)]
    #[cfg(not(windows))]
    pub(crate) fn text(&mut self, _text: &str) -> Result<(), String> {
        Err("当前版本仅支持 Windows 输入".into())
    }
}

#[cfg(windows)]
fn send_inputs(inputs: &[windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT]) -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT};
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent as usize != inputs.len() {
        return Err(format!("SendInput 失败：{}", std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(windows)]
fn key_to_vk(key: Key) -> u16 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    match key {
        Key::Control => VK_CONTROL,
        Key::Shift => VK_SHIFT,
        Key::Alt => VK_MENU,
        Key::Meta => VK_LWIN,
        Key::Return => VK_RETURN,
        Key::Tab => VK_TAB,
        Key::Escape => VK_ESCAPE,
        Key::Space => VK_SPACE,
        Key::Backspace => VK_BACK,
        Key::Delete => VK_DELETE,
        Key::LeftArrow => VK_LEFT,
        Key::RightArrow => VK_RIGHT,
        Key::UpArrow => VK_UP,
        Key::DownArrow => VK_DOWN,
        Key::Home => VK_HOME,
        Key::End => VK_END,
        Key::PageUp => VK_PRIOR,
        Key::PageDown => VK_NEXT,
        Key::F1 => VK_F1,
        Key::F2 => VK_F2,
        Key::F3 => VK_F3,
        Key::F4 => VK_F4,
        Key::F5 => VK_F5,
        Key::F6 => VK_F6,
        Key::F7 => VK_F7,
        Key::F8 => VK_F8,
        Key::F9 => VK_F9,
        Key::F10 => VK_F10,
        Key::F11 => VK_F11,
        Key::F12 => VK_F12,
        Key::Other(vk) => vk as u16,
        Key::Unicode(_) => 0,
    }
}

#[cfg(windows)]
fn is_extended_vk(vk: u16) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    matches!(
        vk,
        VK_RMENU
            | VK_RCONTROL
            | VK_LWIN
            | VK_RWIN
            | VK_UP
            | VK_DOWN
            | VK_LEFT
            | VK_RIGHT
            | VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_NUMLOCK
            | VK_SNAPSHOT
            | VK_DIVIDE
    )
}

#[cfg(windows)]
fn send_vk(vk: u16, direction: Direction) -> Result<(), String> {
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::{
            GetKeyboardLayout, MapVirtualKeyExW, INPUT, INPUT_KEYBOARD, KEYBDINPUT,
            KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC_EX,
        },
        WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    };
    let scan = unsafe {
        let fg = GetForegroundWindow();
        let tid = if fg.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        };
        let layout = GetKeyboardLayout(tid);
        (MapVirtualKeyExW(vk as u32, MAPVK_VK_TO_VSC_EX, layout) & 0xFF) as u16
    };
    let ext = if is_extended_vk(vk) {
        KEYEVENTF_EXTENDEDKEY
    } else {
        0
    };
    let make = |extra_flags: u32| -> INPUT {
        let mut input: INPUT = unsafe { std::mem::zeroed() };
        input.r#type = INPUT_KEYBOARD;
        input.Anonymous.ki = KEYBDINPUT {
            wVk: vk,
            wScan: scan,
            dwFlags: ext | extra_flags,
            time: 0,
            dwExtraInfo: 0,
        };
        input
    };
    match direction {
        Direction::Press => send_inputs(&[make(0)]),
        Direction::Release => send_inputs(&[make(KEYEVENTF_KEYUP)]),
        Direction::Click => send_inputs(&[make(0), make(KEYEVENTF_KEYUP)]),
    }
}

#[cfg(windows)]
fn send_unicode_char(ch: char, direction: Direction) -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    };
    let mut utf16 = [0u16; 2];
    let units = ch.encode_utf16(&mut utf16);
    let mut inputs = Vec::with_capacity(units.len() * 2);
    for &unit in units.iter() {
        let make = |flags: u32| -> INPUT {
            let mut input: INPUT = unsafe { std::mem::zeroed() };
            input.r#type = INPUT_KEYBOARD;
            input.Anonymous.ki = KEYBDINPUT {
                wVk: 0,
                wScan: unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            };
            input
        };
        match direction {
            Direction::Press => inputs.push(make(KEYEVENTF_UNICODE)),
            Direction::Release => inputs.push(make(KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)),
            Direction::Click => {
                inputs.push(make(KEYEVENTF_UNICODE));
                inputs.push(make(KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
        }
    }
    send_inputs(&inputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn key_mapping_and_extended_flags_cover_navigation_and_oem_keys() {
        assert_eq!(key_to_vk(Key::Control), 0x11);
        assert_eq!(key_to_vk(Key::Return), 0x0D);
        assert_eq!(key_to_vk(Key::Other(0x56)), 0x56);
        assert!(is_extended_vk(key_to_vk(Key::Delete)));
        assert!(is_extended_vk(key_to_vk(Key::LeftArrow)));
        assert!(!is_extended_vk(0x56));
    }
}
