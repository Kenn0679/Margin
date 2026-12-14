use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Controls::Dialogs::*;

pub fn pick(jpeg: bool) {
    let owner = HWND(crate::island::hwnd() as *mut _);
    let Some(input) = dialog(owner, false, jpeg) else { return };
    let Some(output) = dialog(owner, true, jpeg) else { return };
    if input == output { return; }
    let result = std::fs::metadata(&input).ok().filter(|m| m.len() <= 48 * 1024 * 1024)
        .and_then(|_| std::fs::read(&input).ok())
        .and_then(|bytes| {
            let graphics = crate::ui::surface::shared_graphics()?;
            let image = graphics.decode_image(&bytes).ok()?;
            if jpeg { graphics.write_jpeg(&output, &image).ok() }
            else { graphics.write_pbgra_png(&output, image.width, image.height, &image.pbgra).ok() }
        });
    crate::island::announce(if result.is_some() { "Image converted" } else { "Image conversion failed" }.into());
}

fn dialog(owner: HWND, save: bool, jpeg: bool) -> Option<PathBuf> {
    let mut file = vec![0u16; 32_768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32, hwndOwner: owner,
        lpstrFilter: if !save { w!("Images\0*.png;*.jpg;*.jpeg;*.bmp;*.gif;*.tiff;*.webp\0") }
            else if jpeg { w!("JPEG\0*.jpg\0") } else { w!("PNG\0*.png\0") },
        lpstrDefExt: if jpeg { w!("jpg") } else { w!("png") },
        lpstrFile: PWSTR(file.as_mut_ptr()), nMaxFile: file.len() as u32,
        Flags: OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST |
            if save { OFN_OVERWRITEPROMPT } else { OFN_FILEMUSTEXIST },
        ..OPENFILENAMEW::default()
    };
    let accepted = unsafe {
        if save { GetSaveFileNameW(&mut dialog) } else { GetOpenFileNameW(&mut dialog) }.as_bool()
    };
    if !accepted { return None; }
    let len = file.iter().position(|&w| w == 0)?;
    Some(std::ffi::OsString::from_wide(&file[..len]).into())
}
