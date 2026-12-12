use std::{ffi::c_void, ptr, time::SystemTime};

use rdev::{Button, Event, EventType, Key};

type EventRef = *mut c_void;
type TapRef = *mut c_void;
type RunLoopRef = *mut c_void;

#[repr(C)]
struct Point {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGEventTapCreate(
        location: u32,
        placement: u32,
        options: u32,
        mask: u64,
        callback: unsafe extern "C" fn(*mut c_void, u32, EventRef, *mut c_void) -> EventRef,
        user_info: *mut c_void,
    ) -> TapRef;
    fn CGEventTapEnable(tap: TapRef, enable: bool);
    fn CGEventTapIsEnabled(tap: TapRef) -> bool;
    fn CGEventGetIntegerValueField(event: EventRef, field: u32) -> i64;
    fn CGEventGetLocation(event: EventRef) -> Point;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFMachPortCreateRunLoopSource(
        allocator: *const c_void,
        port: TapRef,
        order: isize,
    ) -> *mut c_void;
    fn CFMachPortInvalidate(port: TapRef);
    fn CFRunLoopGetCurrent() -> RunLoopRef;
    fn CFRunLoopAddSource(run_loop: RunLoopRef, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRun();
    fn CFRunLoopStop(run_loop: RunLoopRef);
    fn CFRelease(value: *const c_void);
    static kCFRunLoopCommonModes: *const c_void;
}

struct Listener<F> {
    callback: F,
    tap: TapRef,
    run_loop: RunLoopRef,
    error: Option<String>,
}

fn key_from_code(code: u32) -> Key {
    match code {
        53 => Key::Escape,
        97 => Key::F6,
        98 => Key::F7,
        100 => Key::F8,
        101 => Key::F9,
        109 => Key::F10,
        103 => Key::F11,
        111 => Key::F12,
        _ => Key::Unknown(code),
    }
}

unsafe extern "C" fn event_callback<F: FnMut(Event)>(
    _proxy: *mut c_void,
    event_type: u32,
    event: EventRef,
    user_info: *mut c_void,
) -> EventRef {
    let listener = unsafe { &mut *(user_info as *mut Listener<F>) };
    if matches!(event_type, 0xffff_fffe | 0xffff_ffff) {
        unsafe {
            CGEventTapEnable(listener.tap, true);
            if !CGEventTapIsEnabled(listener.tap) {
                listener.error = Some("macOS disabled the global input listener".to_owned());
                CFRunLoopStop(listener.run_loop);
            }
        }
        return event;
    }

    let converted = match event_type {
        1 => Some(EventType::ButtonPress(Button::Left)),
        2 => Some(EventType::ButtonRelease(Button::Left)),
        3 => Some(EventType::ButtonPress(Button::Right)),
        4 => Some(EventType::ButtonRelease(Button::Right)),
        5..=7 | 27 => {
            let point = unsafe { CGEventGetLocation(event) };
            Some(EventType::MouseMove {
                x: point.x,
                y: point.y,
            })
        }
        10 | 11 => {
            let code = unsafe { CGEventGetIntegerValueField(event, 9) } as u32;
            let key = key_from_code(code);
            Some(if event_type == 10 {
                EventType::KeyPress(key)
            } else {
                EventType::KeyRelease(key)
            })
        }
        25 | 26 => {
            let button = match unsafe { CGEventGetIntegerValueField(event, 3) } {
                2 => Button::Middle,
                number => Button::Unknown(number as u8),
            };
            Some(if event_type == 25 {
                EventType::ButtonPress(button)
            } else {
                EventType::ButtonRelease(button)
            })
        }
        _ => None,
    };
    if let Some(event_type) = converted {
        (listener.callback)(Event {
            time: SystemTime::now(),
            name: None,
            event_type,
        });
    }
    event
}

pub fn listen<F: FnMut(Event)>(callback: F) -> Result<(), String> {
    if !unsafe { CGPreflightListenEventAccess() } {
        return Err(
            "Allow Clicksmith in macOS Privacy & Security > Input Monitoring, then restart it"
                .to_owned(),
        );
    }
    let mut listener = Listener {
        callback,
        tap: ptr::null_mut(),
        run_loop: unsafe { CFRunLoopGetCurrent() },
        error: None,
    };
    let mask = [1, 2, 3, 4, 5, 6, 7, 10, 11, 25, 26, 27]
        .into_iter()
        .fold(0_u64, |mask, event| mask | (1 << event));
    let tap = unsafe {
        CGEventTapCreate(
            0,
            0,
            1,
            mask,
            event_callback::<F>,
            &mut listener as *mut _ as *mut c_void,
        )
    };
    if tap.is_null() {
        return Err("Could not create the macOS global input listener".to_owned());
    }
    listener.tap = tap;
    let source = unsafe { CFMachPortCreateRunLoopSource(ptr::null(), tap, 0) };
    if source.is_null() {
        unsafe {
            CFMachPortInvalidate(tap);
            CFRelease(tap);
        }
        return Err("Could not create the macOS input listener run loop".to_owned());
    }
    unsafe {
        CFRunLoopAddSource(listener.run_loop, source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
        if CGEventTapIsEnabled(tap) {
            CFRunLoopRun();
        } else {
            listener.error = Some("Could not enable the macOS global input listener".to_owned());
        }
        CFMachPortInvalidate(tap);
        CFRelease(source);
        CFRelease(tap);
    }
    match listener.error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> EventRef;
    }

    fn deliver<F: FnMut(Event)>(listener: &mut Listener<F>, event_type: u32, event: EventRef) {
        unsafe {
            event_callback::<F>(
                ptr::null_mut(),
                event_type,
                event,
                listener as *mut _ as *mut c_void,
            );
        }
    }

    #[test]
    fn converts_function_key_press_and_release_without_posting_input() {
        let mut events = Vec::new();
        let mut listener = Listener {
            callback: |event: Event| events.push(event.event_type),
            tap: ptr::null_mut(),
            run_loop: ptr::null_mut(),
            error: None,
        };
        for code in [97, 98, 100, 101, 109, 103, 111] {
            for (down, event_type) in [(true, 10), (false, 11)] {
                let event = unsafe { CGEventCreateKeyboardEvent(ptr::null(), code, down) };
                assert!(!event.is_null());
                deliver(&mut listener, event_type, event);
                unsafe {
                    CFRelease(event);
                }
            }
        }
        assert_eq!(
            events,
            [
                Key::F6,
                Key::F7,
                Key::F8,
                Key::F9,
                Key::F10,
                Key::F11,
                Key::F12
            ]
            .into_iter()
            .flat_map(|key| [EventType::KeyPress(key), EventType::KeyRelease(key)])
            .collect::<Vec<_>>()
        );
    }
}
