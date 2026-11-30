use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

const NORMAL_MUTEX: &str = "Local\\TrayRadio_Normal_Instance";
const DEV_MUTEX: &str = "Local\\TrayRadio_Dev_Instance";

/// RAII single-instance mutex guard (`SINGLE_NORMAL_INSTANCE`, `NATIVE_LIFETIMES`).
pub struct InstanceGuard {
    handle: HANDLE,
}

impl InstanceGuard {
    pub fn acquire(development: bool) -> Result<Option<Self>, String> {
        let name = if development { DEV_MUTEX } else { NORMAL_MUTEX };
        Self::acquire_named(name)
    }

    pub fn acquire_named(name: &str) -> Result<Option<Self>, String> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated and valid for the duration of `CreateMutexW`.
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }
            .map_err(|e| format!("CreateMutexW({name}) failed: {e}"))?;
        // SAFETY: Reading last error immediately after CreateMutexW on the same thread.
        let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if already_exists {
            // SAFETY: `handle` is a valid owned mutex handle returned by CreateMutexW.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(Self { handle }))
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: `self.handle` is owned exclusively by this guard.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicate_same_name_and_allows_distinct_dev_name() {
        let pid = std::process::id();
        let normal_name = format!("Local\\TrayRadioTest_Normal_{pid}");
        let dev_name = format!("Local\\TrayRadioTest_Dev_{pid}");

        let g1 = InstanceGuard::acquire_named(&normal_name)
            .unwrap()
            .expect("first acquire should succeed");
        let dup = InstanceGuard::acquire_named(&normal_name).unwrap();
        assert!(
            dup.is_none(),
            "second acquire of same mutex must be rejected"
        );

        let dev = InstanceGuard::acquire_named(&dev_name)
            .unwrap()
            .expect("dev mutex must coexist with normal mutex");

        drop(g1);
        drop(dev);

        let reacquired = InstanceGuard::acquire_named(&normal_name).unwrap();
        assert!(
            reacquired.is_some(),
            "releasing guard should allow re-acquire"
        );
    }
}
