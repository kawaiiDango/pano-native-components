use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt;

use windows::Win32::Foundation::{
    ERROR_INVALID_DATA, ERROR_INVALID_PARAMETER, HLOCAL, HWND, LPARAM, LocalFree, NTE_BAD_DATA,
    NTE_BAD_KEY_STATE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_NCACTIVATE};
use windows::core::{PCSTR, PCWSTR, w};
use windows_version::OsVersion;

pub fn apply_dark_mode_to_window(handle: i64, is_dark: bool) {
    let use_dark: i32 = if is_dark { 1 } else { 0 };
    let hwnd = HWND(handle as _);

    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &use_dark as *const _ as _,
            std::mem::size_of_val(&use_dark) as u32,
        )
        .unwrap_or_else(|e| {
            log::error!("Failed to set DWMWA_USE_IMMERSIVE_DARK_MODE for window {handle}: {e}");
        });
    }
}

pub fn apply_blur_to_window(handle: i64) {
    // Windows 11 21H2 is build 10.0.22000
    if OsVersion::current() < OsVersion::new(10, 0, 0, 22000) {
        return;
    }

    let hwnd = HWND(handle as _);
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    let corner_pref = DWMWCP_ROUND;

    unsafe {
        // WM_NCACTIVATE before setting the backdrop, to get the stuck focus effect
        SendMessageW(hwnd, WM_NCACTIVATE, Some(WPARAM(1)), Some(LPARAM(-1)));

        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &DWMSBT_TRANSIENTWINDOW as *const _ as _,
            std::mem::size_of_val(&DWMSBT_TRANSIENTWINDOW) as u32,
        )
        .unwrap_or_else(|e| {
            log::error!("Failed to set DWMWA_SYSTEMBACKDROP_TYPE: {e}");
        });

        // Extend the frame into the entire client area so the backdrop
        // is actually visible through it, not just at the (nonexistent) border.
        DwmExtendFrameIntoClientArea(hwnd, &margins).unwrap_or_else(|e| {
            log::error!("Failed to extend frame into client area: {e}");
        });

        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        )
        .unwrap_or_else(|e| {
            log::error!("Failed to set DWMWA_WINDOW_CORNER_PREFERENCE: {e}");
        });
    }
}

pub fn is_file_locked(path: &str) -> bool {
    let file = OpenOptions::new()
        .create_new(false)
        .write(false)
        .read(true)
        .share_mode(0)
        .open(path);

    match file {
        Ok(_) => false,
        Err(err) => {
            // log::error!("Error opening file '{path}': {err}");
            err.raw_os_error() == Some(32) // ERROR_SHARING_VIOLATION
        }
    }
}

pub fn set_process_flags() {
    // Ordinals from uxtheme.dll (undocumented, stable since Win10 1903)
    const ORD_SET_PREFERRED_APP_MODE: usize = 135;
    type FnSetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;

    unsafe {
        if let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll"))
            && let Some(set_preferred_app_mode) =
                GetProcAddress(uxtheme, PCSTR(ORD_SET_PREFERRED_APP_MODE as _))
        {
            let set_preferred_app_mode: FnSetPreferredAppMode =
                std::mem::transmute(set_preferred_app_mode);
            // PreferredAppMode::AllowDark = 1
            set_preferred_app_mode(1);
        }
    }
}

unsafe extern "system" {
    fn AttachConsole(dw_process_id: u32) -> i32;
}

pub fn attach_parent_console() -> bool {
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF; // (DWORD)-1
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 }
}

fn blob_of(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        // DPAPI only reads from input blobs
        pbData: bytes.as_ptr() as *mut u8,
    }
}

/// Copies the buffer that DPAPI allocated into a `Vec` and frees it.
///
/// # Safety
/// `blob` must have been filled in by a successful DPAPI call, and not be used afterwards.
unsafe fn take_blob(blob: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    // SAFETY: DPAPI returns `cbData` readable bytes at `pbData`, allocated with LocalAlloc
    unsafe {
        let copy = std::slice::from_raw_parts(blob.pbData, blob.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(blob.pbData as _)));
        copy
    }
}

/// Encrypts `data` with the current Windows user's DPAPI key, without showing a UI.
pub fn protect_data(data: &[u8], entropy: &[u8]) -> windows::core::Result<Vec<u8>> {
    let mut data_out = CRYPT_INTEGER_BLOB::default();

    unsafe {
        CryptProtectData(
            &blob_of(data),
            PCWSTR::null(),
            Some(&blob_of(entropy)),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    }?;

    // SAFETY: the call above succeeded
    Ok(unsafe { take_blob(data_out) })
}

/// Reverses [`protect_data`].
///
/// - `Ok(Some(_))`: the plaintext.
/// - `Ok(None)`: this blob can never be opened by this user with this entropy. It was protected
///   by another user or machine, with other entropy, or it is corrupt or empty.
/// - `Err(_)`: any other failure. It says nothing about the blob, and a later call may work.
pub fn unprotect_data(blob: &[u8], entropy: &[u8]) -> windows::core::Result<Option<Vec<u8>>> {
    if blob.is_empty() {
        return Ok(None);
    }

    let mut data_out = CRYPT_INTEGER_BLOB::default();

    let result = unsafe {
        CryptUnprotectData(
            &blob_of(blob),
            None,
            Some(&blob_of(entropy)),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };

    match result {
        // SAFETY: the call above succeeded
        Ok(()) => Ok(Some(unsafe { take_blob(data_out) })),
        // CryptUnprotectData doesn't document its error codes. These are the ones known to
        // mean that the blob can't be opened. Any code missing here is returned as an error,
        // which the caller treats as temporary, so it never destroys a good key.
        Err(e)
            if [
                // corrupt blob or other entropy
                ERROR_INVALID_DATA.to_hresult(),
                ERROR_INVALID_PARAMETER.to_hresult(),
                NTE_BAD_DATA,
                // another Windows user or profile, or a reset account
                NTE_BAD_KEY_STATE,
            ]
            .contains(&e.code()) =>
        {
            log::warn!("CryptUnprotectData: this blob can't be opened: {e}");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTROPY: &[u8] = b"pano-scrobbler/test";

    #[test]
    fn round_trip() {
        let blob = protect_data(b"secret", ENTROPY).expect("protect");
        assert_ne!(blob, b"secret");

        let plain = unprotect_data(&blob, ENTROPY).expect("unprotect");
        assert_eq!(plain.as_deref(), Some(&b"secret"[..]));
    }

    #[test]
    fn bad_input_is_unreadable() {
        let mut blob = protect_data(b"abc", ENTROPY).expect("protect");
        let wrong_entropy = unprotect_data(&blob, b"something else");
        *blob.last_mut().unwrap() ^= 1;

        for result in [
            wrong_entropy,
            unprotect_data(&blob, ENTROPY),
            unprotect_data(b"not a dpapi blob", ENTROPY),
            unprotect_data(&[], ENTROPY),
        ] {
            assert!(matches!(result, Ok(None)), "got {result:?}");
        }
    }
}
