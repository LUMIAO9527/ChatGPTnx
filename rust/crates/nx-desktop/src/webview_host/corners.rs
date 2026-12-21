//! Win32 window regions are binary. Keep fully covered pixels in the owner
//! and composite the fractional pixels in four small, non-interactive layers.
use super::com::{wide, Ptr};
use std::ptr::null_mut;
#[link(name = "user32")]
extern "system" {
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Ptr,
        menu: Ptr,
        instance: Ptr,
        param: Ptr,
    ) -> Ptr;
    fn DestroyWindow(hwnd: Ptr) -> i32;
    fn SetWindowRgn(hwnd: Ptr, region: Ptr, redraw: i32) -> i32;
    fn ShowWindow(hwnd: Ptr, cmd: i32) -> i32;
    fn GetWindowRect(hwnd: Ptr, r: *mut [i32; 4]) -> i32;
    fn UpdateLayeredWindow(
        hwnd: Ptr,
        dest: Ptr,
        at: *const [i32; 2],
        size: *const [i32; 2],
        src: Ptr,
        from: *const [i32; 2],
        key: u32,
        blend: *const [u8; 4],
        flags: u32,
    ) -> i32;
}
#[link(name = "gdi32")]
extern "system" {
    fn ExtCreateRegion(transform: Ptr, len: u32, region: *const i32) -> Ptr;
    fn DeleteObject(obj: Ptr) -> i32;
    fn CreateCompatibleDC(dc: Ptr) -> Ptr;
    fn DeleteDC(dc: Ptr) -> i32;
    fn CreateDIBSection(
        dc: Ptr,
        info: *const i32,
        usage: u32,
        data: *mut Ptr,
        section: Ptr,
        offset: u32,
    ) -> Ptr;
    fn SelectObject(dc: Ptr, obj: Ptr) -> Ptr;
}
fn coverage(r: i32) -> Vec<u8> {
    let mut mask = Vec::with_capacity((r * r) as usize);
    for y in 0..r {
        for x in 0..r {
            let mut count = 0;
            for sy in 0..8 {
                for sx in 0..8 {
                    let dx = (r - x) * 16 - 2 * sx - 1;
                    let dy = (r - y) * 16 - 2 * sy - 1;
                    count += i32::from(dx * dx + dy * dy <= r * r * 256);
                }
            }
            mask.push(((count * 255 + 32) / 64) as u8);
        }
    }
    mask
}
fn region_data(w: i32, h: i32, r: i32, mask: &[u8]) -> Vec<i32> {
    let n = r * 2 + 1;
    let mut data = vec![32, 1, n, n * 16, 0, 0, w, h];
    let inset = |y: i32| {
        mask[(y * r) as usize..((y + 1) * r) as usize]
            .iter()
            .take_while(|a| **a < 255)
            .count() as i32
    };
    for y in 0..r {
        let x = inset(y);
        data.extend([x, y, w - x, y + 1]);
    }
    data.extend([0, r, w, h - r]);
    for y in (0..r).rev() {
        let x = inset(y);
        data.extend([x, h - y - 1, w - x, h - y]);
    }
    data
}
fn pixels(mask: &[u8], r: usize, corner: usize, bgra: [u8; 4]) -> Vec<u32> {
    let mul = |a: u8, b: u8| ((a as u32 * b as u32 + 127) / 255) as u8;
    (0..r * r)
        .map(|i| {
            let mut x = i % r;
            let mut y = i / r;
            if corner & 1 != 0 {
                x = r - 1 - x;
            }
            if corner & 2 != 0 {
                y = r - 1 - y;
            }
            let a = mask[y * r + x];
            if a == 255 {
                return 0;
            }
            let a = mul(a, bgra[3]);
            u32::from_le_bytes([mul(bgra[0], a), mul(bgra[1], a), mul(bgra[2], a), a])
        })
        .collect()
}
#[derive(Default)]
pub(super) struct Edges {
    layers: Vec<Ptr>,
}
impl Edges {
    #[cfg(test)]
    pub fn check(&self, visible: bool) {
        extern "system" {
            fn IsWindowVisible(h: Ptr) -> i32;
        }
        assert_eq!(self.layers.len(), 4);
        for h in &self.layers {
            assert_eq!(unsafe { IsWindowVisible(*h) } != 0, visible);
        }
    }
    pub fn clear(&mut self) {
        for layer in self.layers.drain(..) {
            unsafe {
                DestroyWindow(layer);
            }
        }
    }
    pub fn visible(&self, show: bool) {
        for &layer in &self.layers {
            unsafe {
                ShowWindow(layer, if show { 8 } else { 0 });
            }
        }
    }
    pub fn apply(&mut self, owner: Ptr, w: i32, h: i32, r: i32, color: [u8; 4]) -> bool {
        if !(1..=256).contains(&r) || w <= 2 * r || h <= 2 * r {
            return false;
        }
        let mask = coverage(r);
        let data = region_data(w, h, r, &mask);
        let mut rect = [0; 4];
        // SAFETY: Owned STATIC windows never activate or accept input. All GDI
        // resources are released on this STA, except the region transferred to Windows.
        unsafe {
            if GetWindowRect(owner, &mut rect) == 0 {
                return false;
            }
            while self.layers.len() < 4 {
                let layer = CreateWindowExW(
                    0x080800a0,
                    wide("STATIC").as_ptr(),
                    wide("ChatGPTnx Corner Edge").as_ptr(),
                    0x80000000,
                    0,
                    0,
                    r,
                    r,
                    owner,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                );
                if layer.is_null() {
                    return false;
                }
                self.layers.push(layer);
            }
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return false;
            }
            let info = [40, r, -r, 32 << 16 | 1, 0, 0, 0, 0, 0, 0];
            let mut bits = null_mut();
            let bmp = CreateDIBSection(dc, info.as_ptr(), 0, &mut bits, null_mut(), 0);
            if bmp.is_null() {
                DeleteDC(dc);
                return false;
            }
            let old = SelectObject(dc, bmp);
            let ok = !old.is_null()
                && !bits.is_null()
                && self.layers.iter().enumerate().all(|(i, &layer)| {
                    let buf = pixels(&mask, r as usize, i, color);
                    std::ptr::copy_nonoverlapping(buf.as_ptr(), bits.cast::<u32>(), buf.len());
                    let at = [
                        rect[0] + if i & 1 != 0 { w - r } else { 0 },
                        rect[1] + if i & 2 != 0 { h - r } else { 0 },
                    ];
                    UpdateLayeredWindow(
                        layer,
                        null_mut(),
                        &at,
                        &[r, r],
                        dc,
                        &[0, 0],
                        0,
                        &[0, 0, 255, 1],
                        2,
                    ) != 0
                });
            if !old.is_null() {
                SelectObject(dc, old);
            }
            DeleteObject(bmp);
            DeleteDC(dc);
            if !ok {
                return false;
            }
            let region = ExtCreateRegion(null_mut(), (data.len() * 4) as u32, data.as_ptr());
            if region.is_null() {
                return false;
            }
            if SetWindowRgn(owner, region, 1) == 0 {
                DeleteObject(region);
                return false;
            }
        }
        true
    }
    pub fn reset(&mut self, owner: Ptr) {
        self.clear();
        unsafe {
            SetWindowRgn(owner, null_mut(), 1);
        }
    }
}
impl Drop for Edges {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quarters_own_only_partial_pixels_at_each_scale() {
        for r in [16, 20, 24, 28, 32, 48] {
            let mask = coverage(r);
            let data = region_data(313, 459, r, &mask);
            let size = r as usize;
            assert!(mask.iter().filter(|a| **a > 0 && **a < 255).count() >= size);
            for i in 0..4 {
                let buf = pixels(&mask, size, i, [255; 4]);
                for y in 0..size {
                    for x in 0..size {
                        let row = if i & 2 == 0 { y } else { size - 1 - y };
                        let col = if i & 1 == 0 { x } else { size - 1 - x };
                        let start = 8 + 4 * if i & 2 == 0 { y } else { size + 1 + y };
                        let full = if i & 1 == 0 {
                            x >= data[start] as usize
                        } else {
                            313 - size + x < data[start + 2] as usize
                        };
                        let alpha = buf[y * size + x] >> 24;
                        assert_eq!(
                            if full { 255 } else { alpha },
                            mask[row * size + col] as u32
                        );
                        if full {
                            assert_eq!(alpha, 0);
                        }
                    }
                }
            }
        }
    }
}
