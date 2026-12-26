use gpui::{Keystroke, Modifiers};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MAPVK_VK_TO_CHAR, MapVirtualKeyW, ToUnicode, VIRTUAL_KEY, VK_0, VK_9, VK_ABNT_C1,
    VK_APPS, VK_BACK, VK_BROWSER_BACK, VK_BROWSER_FORWARD, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END,
    VK_ESCAPE, VK_F1, VK_F24, VK_HOME, VK_INSERT, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_OEM_1,
    VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_8, VK_OEM_102, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP,
};

fn held(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(i32::from(key.0)) < 0 }
}

pub(super) fn modifiers() -> Modifiers {
    Modifiers {
        control: held(VK_CONTROL),
        alt: held(VK_MENU),
        shift: held(VK_SHIFT),
        platform: held(VK_LWIN) || held(VK_RWIN),
        function: false,
    }
}

pub(super) fn is_modifier(key: u32) -> bool {
    [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN]
        .iter()
        .any(|modifier| u32::from(modifier.0) == key)
}

pub(super) fn keystroke(key: u32, scan_code: u32, mut modifiers: Modifiers) -> Option<Keystroke> {
    let key = VIRTUAL_KEY(u16::try_from(key).ok()?);
    let name = match named(key) {
        Some(name) => name,
        None if modifiers.shift && shifts(key) => {
            let shifted = shifted(key, scan_code)?;
            modifiers.shift = false;
            shifted
        }
        None => {
            let character = unsafe { MapVirtualKeyW(u32::from(key.0), MAPVK_VK_TO_CHAR) } & 0xffff;
            char::from_u32(character)
                .filter(|character| *character != '\0')?
                .to_ascii_lowercase()
                .to_string()
        }
    };
    Some(Keystroke {
        modifiers,
        key: name,
        key_char: None,
    })
}

fn named(key: VIRTUAL_KEY) -> Option<String> {
    if (VK_F1.0..=VK_F24.0).contains(&key.0) {
        return Some(format!("f{}", key.0 - VK_F1.0 + 1));
    }
    let name = match key {
        VK_SPACE => "space",
        VK_BACK => "backspace",
        VK_RETURN => "enter",
        VK_TAB => "tab",
        VK_UP => "up",
        VK_DOWN => "down",
        VK_RIGHT => "right",
        VK_LEFT => "left",
        VK_HOME => "home",
        VK_END => "end",
        VK_PRIOR => "pageup",
        VK_NEXT => "pagedown",
        VK_BROWSER_BACK => "back",
        VK_BROWSER_FORWARD => "forward",
        VK_ESCAPE => "escape",
        VK_INSERT => "insert",
        VK_DELETE => "delete",
        VK_APPS => "menu",
        _ => return None,
    };
    Some(name.to_owned())
}

fn shifts(key: VIRTUAL_KEY) -> bool {
    (VK_0.0..=VK_9.0).contains(&key.0)
        || [
            VK_OEM_1,
            VK_OEM_2,
            VK_OEM_3,
            VK_OEM_4,
            VK_OEM_5,
            VK_OEM_6,
            VK_OEM_7,
            VK_OEM_8,
            VK_OEM_102,
            VK_OEM_COMMA,
            VK_OEM_MINUS,
            VK_OEM_PERIOD,
            VK_OEM_PLUS,
            VK_ABNT_C1,
        ]
        .contains(&key)
}

fn shifted(key: VIRTUAL_KEY, scan_code: u32) -> Option<String> {
    const KEEP_KEYBOARD_STATE: u32 = 0x5;
    let mut state = [0; 256];
    state[usize::from(VK_SHIFT.0)] = 0x80;
    let mut text = [0; 8];
    let length = unsafe {
        ToUnicode(
            u32::from(key.0),
            scan_code,
            Some(&state),
            &mut text,
            KEEP_KEYBOARD_STATE,
        )
    };
    let length = usize::try_from(length.unsigned_abs()).ok()?;
    String::from_utf16(text.get(..length)?)
        .ok()
        .filter(|text| text.chars().next().is_some_and(|first| !first.is_control()))
}
