use crate::paint::{Canvas, HOT, SOFT, WHITE};
use std::{
    ptr::{null, null_mut},
    time::Instant,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::HWND,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{EM_GETSEL, EM_SETLIMITTEXT, EM_SETSEL},
            Input::KeyboardAndMouse::{
                GetFocus, GetKeyState, SetFocus, VK_A, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_LEFT,
                VK_RETURN, VK_SHIFT,
            },
            WindowsAndMessaging::*,
        },
    },
};

const X: f32 = 74.;
const Y: f32 = 215.;
const WIDTH: f32 = 300.;
const SIZE: f32 = 15.;
const LIMIT: usize = 256;

// Native selection offsets are UTF-16 units, Canvas slices are UTF-8 bytes.
struct Stop {
    unit: usize,
    byte: usize,
    x: f32,
}

#[derive(Default)]
pub(super) struct Field {
    edit: HWND,
    blink: Option<Instant>,
    raw: Vec<u16>,
    text: String,
    anchor: usize,
    caret: usize,
    stops: Vec<Stop>,
    scale: f32,
    scroll: f32,
}

impl Field {
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn editing(&self) -> bool {
        self.blink.is_some()
    }

    pub(super) fn focus(&mut self) {
        if !self.editing() {
            self.caret = self.text.encode_utf16().count();
            self.anchor = self.caret;
            self.blink = Some(Instant::now());
        }
    }

    pub(super) fn blur(&mut self) {
        if !self.edit.is_null() {
            self.sync();
            unsafe { DestroyWindow(self.edit) };
            self.edit = null_mut();
        }
        self.blink = None;
        self.scroll = 0.;
    }

    pub(super) fn clear(&mut self) {
        if !self.edit.is_null() {
            unsafe { SetWindowTextW(self.edit, w!("")) };
        }
        self.raw.clear();
        self.text.clear();
        self.stops.clear();
        self.anchor = 0;
        self.caret = 0;
        self.scroll = 0.;
        self.blink = self.blink.map(|_| Instant::now());
    }

    // No WS_VISIBLE: the system handles IME, navigation, undo and clipboard only.
    fn attach(&mut self, hwnd: HWND) {
        self.raw.clear();
        self.raw.extend(self.text.encode_utf16().chain([0]));
        unsafe {
            self.edit = CreateWindowExW(
                0,
                w!("EDIT"),
                self.raw.as_ptr(),
                WS_CHILD | ES_AUTOHSCROLL as u32,
                0,
                0,
                1,
                1,
                hwnd,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            if self.edit.is_null() {
                self.blur();
                return;
            }
            SendMessageW(self.edit, EM_SETLIMITTEXT, LIMIT, 0);
            SendMessageW(self.edit, EM_SETSEL, self.anchor, self.caret as isize);
            SetFocus(self.edit);
        }
    }

    pub(super) fn input(&mut self, hwnd: HWND, msg: Option<&MSG>) -> bool {
        if !self.editing() || msg.is_some_and(|m| self.edit.is_null() || m.hwnd != self.edit) {
            return false;
        }
        if unsafe { GetForegroundWindow() } != hwnd {
            self.blur();
            return msg.is_some();
        }
        let Some(msg) = msg else {
            if self.edit.is_null() {
                self.attach(hwnd);
            } else {
                if unsafe { GetFocus() } != self.edit {
                    unsafe { SetFocus(self.edit) };
                }
                self.sync();
            }
            return false;
        };
        if msg.message != WM_KEYDOWN {
            return false;
        }
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        match msg.wParam as u16 {
            VK_ESCAPE | VK_RETURN => self.blur(),
            VK_A if ctrl => unsafe {
                self.anchor = 0;
                SendMessageW(self.edit, EM_SETSEL, 0, -1);
            },
            VK_BACK if ctrl => unsafe {
                // Classic EDIT can insert DEL for Ctrl+Backspace. Use its own Ctrl+Left boundary.
                let sel = SendMessageW(self.edit, EM_GETSEL, 0, 0) as usize;
                let end = sel >> 16;
                if sel & 0xffff == end {
                    SendMessageW(self.edit, WM_KEYDOWN, VK_LEFT as usize, 0);
                    let start = SendMessageW(self.edit, EM_GETSEL, 0, 0) as usize & 0xffff;
                    SendMessageW(self.edit, EM_SETSEL, start, end as isize);
                }
                SendMessageW(self.edit, WM_CLEAR, 0, 0);
            },
            _ => return false,
        }
        true
    }

    fn sync(&mut self) {
        // WM_SETTEXT resets the modified flag. Compare the actual value, as in Calendar.
        let mut raw = [0; LIMIT + 1];
        let n = unsafe { GetWindowTextW(self.edit, raw.as_mut_ptr(), raw.len() as i32) } as usize;
        if self.raw.as_slice() != &raw[..=n] {
            self.raw.clear();
            self.raw.extend_from_slice(&raw[..=n]);
            self.text.clear();
            // A paste at the length limit can leave a lone surrogate. Don't search for it.
            self.text
                .extend(char::decode_utf16(raw[..n].iter().copied()).flatten());
            self.stops.clear();
            self.blink = Some(Instant::now());
        }
        let sel = unsafe { SendMessageW(self.edit, EM_GETSEL, 0, 0) } as usize;
        let (lo, hi) = (sel & 0xffff, sel >> 16);
        // EM_GETSEL sorts the ends, including when Shift+Left moves the lower one.
        if (lo, hi) != (self.anchor.min(self.caret), self.anchor.max(self.caret)) {
            (self.anchor, self.caret) = if hi == self.anchor {
                (hi, lo)
            } else {
                (lo, hi)
            };
            self.blink = Some(Instant::now());
        }
    }

    pub(super) fn place(&mut self, x: f32) {
        self.focus();
        let x = x - X + self.scroll;
        let unit = self
            .stops
            .windows(2)
            .find(|pair| x < (pair[0].x + pair[1].x) * 0.5)
            .map_or_else(|| self.text.encode_utf16().count(), |pair| pair[0].unit);
        if unsafe { GetKeyState(VK_SHIFT as i32) } >= 0 {
            self.anchor = unit;
        }
        self.caret = unit;
        self.blink = Some(Instant::now());
        if !self.edit.is_null() {
            unsafe { SendMessageW(self.edit, EM_SETSEL, self.anchor, unit as isize) };
        }
    }

    fn layout(&mut self, scale: f32, advance: impl Fn(char) -> f32) -> usize {
        if self.stops.is_empty() || self.scale != scale {
            self.scale = scale;
            self.stops.clear();
            let (mut unit, mut x) = (0, 0.);
            for (byte, ch) in self.text.char_indices() {
                self.stops.push(Stop { unit, byte, x });
                unit += ch.len_utf16();
                x += advance(ch);
            }
            self.stops.push(Stop {
                unit,
                byte: self.text.len(),
                x,
            });
        }
        if !self.editing() {
            return 0;
        }
        let caret = self.position(self.caret);
        let end = self.stops.last().unwrap().x;
        let offset = self
            .scroll
            .min(end - WIDTH)
            .clamp(caret - WIDTH, caret)
            .max(0.);
        let first = &self.stops[self.stops.partition_point(|s| s.x < offset)];
        self.scroll = first.x;
        first.byte
    }

    fn position(&self, unit: usize) -> f32 {
        self.stops[self.stops.partition_point(|s| s.unit <= unit) - 1].x
    }

    pub(super) fn paint(&mut self, c: &mut Canvas) {
        let first = self.layout(c.scale, |ch| c.advance(0, SIZE, ch));
        if let Some(blink) = self.blink {
            let caret = self.position(self.caret) - self.scroll;
            if self.anchor != self.caret {
                let anchor = (self.position(self.anchor) - self.scroll).clamp(0., WIDTH);
                c.pill(
                    X + anchor.min(caret),
                    Y - 10.,
                    (anchor - caret).abs(),
                    20.,
                    HOT,
                );
            } else if blink.elapsed().as_millis() % 1000 < 550 {
                c.pill(X + caret - 0.8, Y - 9., 1.6, 18., WHITE);
            }
        }
        if self.text.is_empty() {
            c.run(0, SIZE, "Трек, артист или альбом", X + 2., Y, WIDTH, SOFT);
        } else {
            c.run(0, SIZE, &self.text[first..], X, Y, WIDTH, WHITE);
        }
    }
}

impl Drop for Field {
    fn drop(&mut self) {
        self.blur();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_and_caret_never_split_a_surrogate_pair_or_utf8_character() {
        let mut f = Field::default();
        f.text.push_str("Я\u{1f3b5}abc");
        f.focus();
        let first = f.layout(1., |_| 100.);
        assert_eq!(&f.text()[first..], "abc");
        assert_eq!(f.position(2), f.position(1));
        assert_eq!(f.position(f.caret) - f.scroll, WIDTH);
        f.place(X - 1.);
        assert_eq!(f.caret, 3);
        f.place(X - 60.);
        assert_eq!(f.caret, 1);
        assert_eq!(f.layout(1., |_| unreachable!()), "Я".len());
        assert_eq!(f.position(f.caret) - f.scroll, 0.);
        f.place(X + 51.);
        assert_eq!(f.caret, 3);
    }

    #[test]
    fn blur_preserves_query_and_clear_resets_a_scrolled_field() {
        let mut f = Field::default();
        f.text.push_str("Музыка");
        f.focus();
        f.layout(1., |_| 70.);
        f.blur();
        assert!(!f.editing());
        assert_eq!(f.text(), "Музыка");
        assert_eq!(f.layout(1., |_| unreachable!()), 0);
        f.focus();
        f.clear();
        assert!(f.editing() && f.text().is_empty());
        assert_eq!(f.layout(1., |_| unreachable!()), 0);
        assert_eq!(f.position(f.caret) - f.scroll, 0.);
    }
}
