//! Optional low-level keyboard hook that intercepts ONLY a bare Windows key tap-and-release
//! to open OxiPlorer's Start Menu while leaving every `Win+*` shortcut (`Win+E`, `Win+R`,
//! `Win+B`, `Win+D`, `Win+L`, `Win+Tab`, `Win+A`, `Win+N`, `Win+V`, `Alt+Tab`) 100% native.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::Win32Result;

// Unassigned virtual key code sent on bare Win release to prevent stock Windows Start Menu
// from opening alongside OxiPlorer's Start Menu (same technique used by Open-Shell / PowerToys).
const VK_UNASSIGNED_MASK: u16 = 0xE8;

thread_local! {
    static HOOK_TARGET_HWND: Cell<isize> = const { Cell::new(0) };
    static HOOK_NOTIFY_MSG: Cell<u32> = const { Cell::new(0) };
    static WIN_DOWN_VK: Cell<u16> = const { Cell::new(0) };
    static WIN_COMBO_USED: Cell<bool> = const { Cell::new(false) };
}

/// Active `WH_KEYBOARD_LL` hook guard; unhooks automatically on `Drop`.
pub struct WinKeyHook {
    handle: HHOOK,
}

impl WinKeyHook {
    /// Installs the bare-Windows-key hook on the current STA message-loop thread.
    ///
    /// Whenever the user taps and releases `Left Win` or `Right Win` without pressing any other
    /// key, posts `notify_msg` to `target_hwnd`. All `Win+*` combinations pass through untouched.
    pub fn install(target_hwnd: HWND, notify_msg: u32) -> Win32Result<Self> {
        HOOK_TARGET_HWND.set(target_hwnd.0 as isize);
        HOOK_NOTIFY_MSG.set(notify_msg);
        WIN_DOWN_VK.set(0);
        WIN_COMBO_USED.set(false);
        // SAFETY: Global low-level keyboard hook dispatched on this thread's message pump.
        let handle = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) }?;
        Ok(Self { handle })
    }
}

impl Drop for WinKeyHook {
    fn drop(&mut self) {
        if !self.handle.0.is_null() {
            // SAFETY: Matches `SetWindowsHookExW` above on the same thread.
            let _ = unsafe { UnhookWindowsHookEx(self.handle) };
            self.handle = HHOOK::default();
        }
        HOOK_TARGET_HWND.set(0);
        WIN_DOWN_VK.set(0);
        WIN_COMBO_USED.set(false);
    }
}

fn modifier_down(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: Read-only async modifier state query.
    unsafe { (GetAsyncKeyState(i32::from(vk.0)) as u16 & 0x8000) != 0 }
}

fn send_unassigned_tap() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(VK_UNASSIGNED_MASK),
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(VK_UNASSIGNED_MASK),
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    // SAFETY: Sends a benign unassigned virtual key press+release to suppress stock Start Menu only.
    let _ = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        // SAFETY: Windows guarantees `lparam` points to `KBDLLHOOKSTRUCT` when `code >= 0`.
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let injected = (kb.flags & LLKHF_INJECTED) != Default::default();
        let vk = kb.vkCode as u16;
        let is_win = vk == VK_LWIN.0 || vk == VK_RWIN.0;
        let msg = wparam.0 as u32;

        if !injected {
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                if is_win {
                    if WIN_DOWN_VK.get() == 0 {
                        WIN_DOWN_VK.set(vk);
                        WIN_COMBO_USED.set(
                            modifier_down(VK_CONTROL)
                                || modifier_down(VK_MENU)
                                || modifier_down(VK_SHIFT),
                        );
                    }
                } else if WIN_DOWN_VK.get() != 0 {
                    WIN_COMBO_USED.set(true);
                }
            } else if (msg == WM_KEYUP || msg == WM_SYSKEYUP) && is_win && WIN_DOWN_VK.get() == vk {
                let was_bare = !WIN_COMBO_USED.get()
                    && !modifier_down(VK_CONTROL)
                    && !modifier_down(VK_MENU)
                    && !modifier_down(VK_SHIFT);
                WIN_DOWN_VK.set(0);
                WIN_COMBO_USED.set(false);
                if was_bare {
                    let raw = HOOK_TARGET_HWND.get();
                    let notify = HOOK_NOTIFY_MSG.get();
                    if raw != 0 && notify != 0 {
                        send_unassigned_tap();
                        // SAFETY: Posts async wake message to `OxiPlorerStartHost` without blocking hook.
                        let _ = unsafe {
                            PostMessageW(HWND(raw as *mut _), notify, WPARAM(0), LPARAM(0))
                        };
                    }
                }
            }
        }
    }
    // SAFETY: Always forwards keyboard events to the next hook so OS shortcuts stay intact.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
