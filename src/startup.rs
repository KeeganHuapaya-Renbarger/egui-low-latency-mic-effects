//! Windows Registry startup manager (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`).

/// Production HKCU Run subkey.
pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Registry value name for this application.
pub const VALUE_NAME: &str = "egui-low-latency-mic-effects";

/// Check if startup with Windows (`--tray`) is currently enabled in the production Run key.
pub fn is_startup_enabled() -> bool {
    is_startup_enabled_at_key(RUN_SUBKEY)
}

/// Enable or disable startup with Windows (`--tray`) in the production Run key.
pub fn set_startup_enabled(enabled: bool) -> Result<(), String> {
    set_startup_enabled_at_key(RUN_SUBKEY, enabled)
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Check if the startup value exists under an explicit HKCU subkey (allows isolated testing).
#[cfg(windows)]
pub fn is_startup_enabled_at_key(subkey: &str) -> bool {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    };

    let subkey_w = to_wide_null(subkey);
    let val_w = to_wide_null(VALUE_NAME);
    let mut hkey: HKEY = std::ptr::null_mut();

    // SAFETY: Win32 Registry API with null-terminated UTF-16 buffers.
    let open_res =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
    if open_res != 0 {
        return false;
    }

    let mut data_type: u32 = 0;
    let mut data_len: u32 = 0;
    let query_res = unsafe {
        RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null_mut(),
            &mut data_type,
            std::ptr::null_mut(),
            &mut data_len,
        )
    };
    unsafe {
        RegCloseKey(hkey);
    }
    query_res == 0 && data_len > 0
}

/// Enable or disable the startup value under an explicit HKCU subkey (writes `"<exe>" --tray`).
#[cfg(windows)]
pub fn set_startup_enabled_at_key(subkey: &str, enabled: bool) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        REG_SZ,
    };

    let subkey_w = to_wide_null(subkey);
    let val_w = to_wide_null(VALUE_NAME);
    let mut hkey: HKEY = std::ptr::null_mut();

    // SAFETY: Win32 Registry API with null-terminated UTF-16 buffers.
    let create_res = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, subkey_w.as_ptr(), &mut hkey) };
    if create_res != 0 {
        return Err(format!("RegCreateKeyW failed with code {create_res}"));
    }

    let res = if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cmd = format!("\"{}\" --tray", exe.display());
        let cmd_w = to_wide_null(&cmd);
        let byte_len = (cmd_w.len() * 2) as u32;
        let set_res = unsafe {
            RegSetValueExW(
                hkey,
                val_w.as_ptr(),
                0,
                REG_SZ,
                cmd_w.as_ptr() as *const u8,
                byte_len,
            )
        };
        if set_res == 0 {
            Ok(())
        } else {
            Err(format!("RegSetValueExW failed with code {set_res}"))
        }
    } else {
        let del_res = unsafe { RegDeleteValueW(hkey, val_w.as_ptr()) };
        // ERROR_FILE_NOT_FOUND (2) is fine when already disabled
        if del_res == 0 || del_res == 2 {
            Ok(())
        } else {
            Err(format!("RegDeleteValueW failed with code {del_res}"))
        }
    };

    unsafe {
        RegCloseKey(hkey);
    }
    res
}

#[cfg(not(windows))]
pub fn is_startup_enabled_at_key(_subkey: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_startup_enabled_at_key(_subkey: &str, _enabled: bool) -> Result<(), String> {
    Ok(())
}

