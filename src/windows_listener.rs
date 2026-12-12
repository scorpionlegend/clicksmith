use std::{cell::RefCell, io, mem::MaybeUninit, ptr, time::SystemTime};

use rdev::{Button, Event, EventType, Key};
use winapi::{
    shared::minwindef::{LPARAM, LRESULT, WPARAM},
    shared::windef::HHOOK,
    um::winuser::{
        CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG,
        MSLLHOOKSTRUCT, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, VK_ESCAPE, VK_F6,
        VK_F7, VK_F8, VK_F9, VK_F10, VK_F11, VK_F12, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN,
        WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
        WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
        WM_XBUTTONDOWN, WM_XBUTTONUP,
    },
};

thread_local! {
    static CALLBACK: RefCell<Option<Box<dyn FnMut(Event)>>> = RefCell::new(None);
}

struct Hook(HHOOK);

impl Drop for Hook {
    fn drop(&mut self) {
        unsafe {
            UnhookWindowsHookEx(self.0);
        }
    }
}

fn key_from_code(code: u32) -> Key {
    match code as i32 {
        VK_ESCAPE => Key::Escape,
        VK_F6 => Key::F6,
        VK_F7 => Key::F7,
        VK_F8 => Key::F8,
        VK_F9 => Key::F9,
        VK_F10 => Key::F10,
        VK_F11 => Key::F11,
        VK_F12 => Key::F12,
        _ => Key::Unknown(code),
    }
}

unsafe extern "system" fn keyboard_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION {
        let key = key_from_code(unsafe { (*(data as *const KBDLLHOOKSTRUCT)).vkCode });
        let event = match message as u32 {
            WM_KEYDOWN | WM_SYSKEYDOWN => Some(EventType::KeyPress(key)),
            WM_KEYUP | WM_SYSKEYUP => Some(EventType::KeyRelease(key)),
            _ => None,
        };
        if let Some(event) = event {
            send_event(event);
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, message, data) }
}

unsafe extern "system" fn mouse_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION {
        let mouse = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        let event = match message as u32 {
            WM_MOUSEMOVE => Some(EventType::MouseMove {
                x: f64::from(mouse.pt.x),
                y: f64::from(mouse.pt.y),
            }),
            WM_LBUTTONDOWN => Some(EventType::ButtonPress(Button::Left)),
            WM_LBUTTONUP => Some(EventType::ButtonRelease(Button::Left)),
            WM_RBUTTONDOWN => Some(EventType::ButtonPress(Button::Right)),
            WM_RBUTTONUP => Some(EventType::ButtonRelease(Button::Right)),
            WM_MBUTTONDOWN => Some(EventType::ButtonPress(Button::Middle)),
            WM_MBUTTONUP => Some(EventType::ButtonRelease(Button::Middle)),
            WM_XBUTTONDOWN => Some(EventType::ButtonPress(Button::Unknown(
                (mouse.mouseData >> 16) as u8,
            ))),
            WM_XBUTTONUP => Some(EventType::ButtonRelease(Button::Unknown(
                (mouse.mouseData >> 16) as u8,
            ))),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = i64::from(((mouse.mouseData >> 16) as i16) / 120);
                let (delta_x, delta_y) = if message as u32 == WM_MOUSEHWHEEL {
                    (delta, 0)
                } else {
                    (0, delta)
                };
                Some(EventType::Wheel { delta_x, delta_y })
            }
            _ => None,
        };
        if let Some(event) = event {
            send_event(event);
        }
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, message, data) }
}

fn send_event(event_type: EventType) {
    CALLBACK.with(|callback| {
        if let Some(callback) = callback.borrow_mut().as_mut() {
            callback(Event {
                time: SystemTime::now(),
                name: None,
                event_type,
            });
        }
    });
}

pub fn listen(callback: impl FnMut(Event) + 'static) -> Result<(), String> {
    CALLBACK.with(|slot| *slot.borrow_mut() = Some(Box::new(callback)));

    let keyboard =
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), ptr::null_mut(), 0) };
    if keyboard.is_null() {
        return Err(format!(
            "Could not install keyboard hook: {}",
            io::Error::last_os_error()
        ));
    }
    let _keyboard = Hook(keyboard);

    let mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), ptr::null_mut(), 0) };
    if mouse.is_null() {
        return Err(format!(
            "Could not install mouse hook: {}",
            io::Error::last_os_error()
        ));
    }
    let _mouse = Hook(mouse);

    loop {
        let mut message = MaybeUninit::<MSG>::uninit();
        let result = unsafe { GetMessageW(message.as_mut_ptr(), ptr::null_mut(), 0, 0) };
        match result {
            -1 => {
                return Err(format!(
                    "Input message loop failed: {}",
                    io::Error::last_os_error()
                ));
            }
            0 => return Ok(()),
            _ => unsafe {
                let message = message.assume_init();
                TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    }
}
