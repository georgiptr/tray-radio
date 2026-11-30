use std::ffi::c_void;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_BINARY,
    RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::PCWSTR;

use crate::startup_logic::{build_run_command, is_our_run_command, is_startup_approved};
use crate::version::RUN_VALUE_NAME;

pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const APPROVED_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// Handle for reading/writing Start with Windows registration.
/// Only constructible in normal (non-development, non-smoke) mode.
#[derive(Debug, Clone)]
pub struct WindowsStartup {
    run_subkey: String,
    approved_subkey: String,
    value_name: String,
    our_command: String,
}

impl WindowsStartup {
    /// Returns `None` outside normal mode so `--development` and smoke runs can never
    /// read or touch the Windows Run registry keys.
    pub fn for_normal_mode(
        development: bool,
        smoke: bool,
        exe_path: &str,
    ) -> Result<Option<Self>, String> {
        if development || smoke {
            return Ok(None);
        }
        let our_command = build_run_command(exe_path)?;
        Ok(Some(Self {
            run_subkey: RUN_SUBKEY.to_string(),
            approved_subkey: APPROVED_SUBKEY.to_string(),
            value_name: RUN_VALUE_NAME.to_string(),
            our_command,
        }))
    }

    pub fn command(&self) -> &str {
        &self.our_command
    }

    /// Reads fresh state from HKCU Run and StartupApproved.
    pub fn is_enabled(&self) -> Result<bool, String> {
        let Some(stored) = read_reg_sz(&self.run_subkey, &self.value_name)? else {
            return Ok(false);
        };
        if !is_our_run_command(&stored, &self.our_command) {
            return Ok(false);
        }
        let approved_bytes = read_reg_binary(&self.approved_subkey, &self.value_name)?;
        Ok(is_startup_approved(approved_bytes.as_deref()))
    }

    /// Enables Start with Windows for this executable, returning any replaced command.
    pub fn enable(&self) -> Result<Option<String>, String> {
        let previous = read_reg_sz(&self.run_subkey, &self.value_name)?;
        let replaced = previous
            .as_deref()
            .filter(|prev| !is_our_run_command(prev, &self.our_command))
            .map(ToOwned::to_owned);

        ensure_key_exists(&self.run_subkey)?;
        write_reg_sz(&self.run_subkey, &self.value_name, &self.our_command)?;
        delete_reg_value(&self.approved_subkey, &self.value_name)?;
        Ok(replaced)
    }

    /// Disables Start with Windows only when the current Run value belongs to this executable.
    pub fn disable(&self) -> Result<bool, String> {
        let Some(stored) = read_reg_sz(&self.run_subkey, &self.value_name)? else {
            return Ok(false);
        };
        if !is_our_run_command(&stored, &self.our_command) {
            return Ok(false);
        }
        delete_reg_value(&self.run_subkey, &self.value_name)?;
        delete_reg_value(&self.approved_subkey, &self.value_name)?;
        Ok(true)
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn ensure_key_exists(subkey: &str) -> Result<(), String> {
    if subkey.is_empty() || subkey.contains('\0') {
        return Err("invalid registry subkey path".to_string());
    }
    let subkey_w = wide_null(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: `subkey_w` is NUL-terminated; `hkey` is closed immediately on success.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if status != WIN32_ERROR(0) {
        return Err(format!("RegCreateKeyExW({subkey}) failed: {status:?}"));
    }
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    Ok(())
}

fn read_reg_sz(subkey: &str, name: &str) -> Result<Option<String>, String> {
    let subkey_w = wide_null(subkey);
    let name_w = wide_null(name);
    let mut byte_len: u32 = 0;
    // SAFETY: Querying required buffer size first with valid NUL-terminated UTF-16 strings.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(name_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut byte_len),
        )
    };
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    if status != WIN32_ERROR(0) {
        return Err(format!(
            "RegGetValueW({subkey}\\{name}) size failed: {status:?}"
        ));
    }
    let u16_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; u16_len.max(1)];
    let mut read_bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` is sized to hold at least `byte_len` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(name_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut read_bytes),
        )
    };
    if status != WIN32_ERROR(0) {
        return Err(format!(
            "RegGetValueW({subkey}\\{name}) read failed: {status:?}"
        ));
    }
    let chars = (read_bytes as usize) / 2;
    let s = String::from_utf16_lossy(&buf[..chars])
        .trim_end_matches('\0')
        .to_string();
    Ok(Some(s))
}

fn read_reg_binary(subkey: &str, name: &str) -> Result<Option<Vec<u8>>, String> {
    let subkey_w = wide_null(subkey);
    let name_w = wide_null(name);
    let mut byte_len: u32 = 0;
    // SAFETY: Querying binary value size with valid NUL-terminated UTF-16 strings.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(name_w.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&mut byte_len),
        )
    };
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    if status != WIN32_ERROR(0) {
        return Err(format!(
            "RegGetValueW({subkey}\\{name}) binary size failed: {status:?}"
        ));
    }
    let mut buf = vec![0u8; byte_len as usize];
    let mut read_bytes = byte_len;
    // SAFETY: `buf` has exact capacity `byte_len`.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(name_w.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut read_bytes),
        )
    };
    if status != WIN32_ERROR(0) {
        return Err(format!(
            "RegGetValueW({subkey}\\{name}) binary read failed: {status:?}"
        ));
    }
    buf.truncate(read_bytes as usize);
    Ok(Some(buf))
}

fn write_reg_sz(subkey: &str, name: &str, value: &str) -> Result<(), String> {
    let subkey_w = wide_null(subkey);
    let name_w = wide_null(name);
    let val_w = wide_null(value);
    let byte_len = (val_w.len() * 2) as u32;
    // SAFETY: All pointers reference live NUL-terminated UTF-16 buffers.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(name_w.as_ptr()),
            REG_SZ.0,
            Some(val_w.as_ptr().cast::<c_void>()),
            byte_len,
        )
    };
    if status != WIN32_ERROR(0) {
        return Err(format!(
            "RegSetKeyValueW({subkey}\\{name}) failed: {status:?}"
        ));
    }
    Ok(())
}

fn delete_reg_value(subkey: &str, name: &str) -> Result<(), String> {
    let subkey_w = wide_null(subkey);
    let name_w = wide_null(name);
    // SAFETY: Valid NUL-terminated UTF-16 strings.
    let status = unsafe {
        RegDeleteKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(name_w.as_ptr()),
        )
    };
    if status == WIN32_ERROR(0) || status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND
    {
        return Ok(());
    }
    Err(format!(
        "RegDeleteKeyValueW({subkey}\\{name}) failed: {status:?}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows::Win32::System::Registry::{REG_BINARY, RegDeleteTreeW};

    impl WindowsStartup {
        fn for_test_keys(
            run_subkey: String,
            approved_subkey: String,
            value_name: String,
            exe_path: &str,
        ) -> Result<Self, String> {
            let our_command = build_run_command(exe_path)?;
            Ok(Self {
                run_subkey,
                approved_subkey,
                value_name,
                our_command,
            })
        }
    }

    struct DisposableRegTree {
        root: String,
    }

    impl DisposableRegTree {
        fn new() -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = format!(
                r"Software\TrayRadioStartupTest-{}-{nanos}",
                std::process::id()
            );
            Self { root }
        }
    }

    impl Drop for DisposableRegTree {
        fn drop(&mut self) {
            let w = wide_null(&self.root);
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
            }
        }
    }

    fn write_approved_bytes(subkey: &str, name: &str, bytes: &[u8]) {
        ensure_key_exists(subkey).unwrap();
        let subkey_w = wide_null(subkey);
        let name_w = wide_null(name);
        let status = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                PCWSTR(name_w.as_ptr()),
                REG_BINARY.0,
                Some(bytes.as_ptr().cast::<c_void>()),
                bytes.len() as u32,
            )
        };
        assert_eq!(status, WIN32_ERROR(0));
    }

    #[test]
    fn development_and_smoke_modes_cannot_construct_startup_handle() {
        let exe = r"C:\Apps\TrayRadio\tray-radio.exe";
        assert!(
            WindowsStartup::for_normal_mode(true, false, exe)
                .unwrap()
                .is_none()
        );
        assert!(
            WindowsStartup::for_normal_mode(false, true, exe)
                .unwrap()
                .is_none()
        );
        assert!(
            WindowsStartup::for_normal_mode(false, false, exe)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn full_disposable_registry_round_trip() {
        let tree = DisposableRegTree::new();
        let run_key = format!(r"{}\Run", tree.root);
        let approved_key = format!(r"{}\StartupApproved\Run", tree.root);

        let copy_a = WindowsStartup::for_test_keys(
            run_key.clone(),
            approved_key.clone(),
            "TrayRadio".into(),
            r"C:\Apps\TrayRadio\tray-radio.exe",
        )
        .unwrap();
        let copy_b = WindowsStartup::for_test_keys(
            run_key.clone(),
            approved_key.clone(),
            "TrayRadio".into(),
            r"C:\OtherCopy\tray-radio.exe",
        )
        .unwrap();

        // Missing Run key starts off; enable creates it.
        assert!(!copy_a.is_enabled().unwrap());
        assert_eq!(copy_a.enable().unwrap(), None);
        assert!(copy_a.is_enabled().unwrap());

        // Another copy does not see it as enabled, and disabling from copy B leaves copy A intact.
        assert!(!copy_b.is_enabled().unwrap());
        assert!(!copy_b.disable().unwrap());
        assert!(copy_a.is_enabled().unwrap());

        // Task Manager disabled mark (odd first byte) shows off; turning on clears it.
        write_approved_bytes(&approved_key, "TrayRadio", &[0x03, 0x00, 0x00, 0x00]);
        assert!(!copy_a.is_enabled().unwrap());
        assert_eq!(copy_a.enable().unwrap(), None);
        assert!(copy_a.is_enabled().unwrap());

        // Enabling copy B replaces copy A and reports the replaced command.
        let replaced = copy_b.enable().unwrap();
        assert_eq!(replaced.as_deref(), Some(copy_a.command()));
        assert!(copy_b.is_enabled().unwrap());
        assert!(!copy_a.is_enabled().unwrap());

        // Disabling copy B removes both values.
        assert!(copy_b.disable().unwrap());
        assert!(!copy_b.is_enabled().unwrap());

        // Invalid key path produces a clear error.
        let bad = WindowsStartup::for_test_keys(
            String::new(),
            approved_key,
            "TrayRadio".into(),
            r"C:\Apps\TrayRadio\tray-radio.exe",
        )
        .unwrap();
        assert!(bad.enable().is_err());
    }
}
