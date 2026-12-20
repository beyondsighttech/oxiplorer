//! Windows DPAPI key wrapping (`CryptProtectData` / `CryptUnprotectData`) and interactive
//! Windows Hello / Windows PIN / Windows Password verification (`IUserConsentVerifierInterop`).

use std::ffi::c_void;

use windows::core::{factory, HSTRING, PCWSTR};
use windows::Foundation::{AsyncOperationCompletedHandler, AsyncStatus, IAsyncOperation};
use windows::Security::Credentials::UI::{
    UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, HWND, WAIT_OBJECT_0};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::System::WinRT::{
    IUserConsentVerifierInterop, RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, SetForegroundWindow,
    TranslateMessage, MSG, PM_REMOVE, QS_ALLINPUT,
};

use crate::window::to_wide;
use crate::{Win32Error, Win32Result};

const VAULT_ENTROPY: &[u8] = b"OxiPlorer.WindowsPinVault.v1";

/// Wraps `plaintext` (e.g. a 256-bit vault key) using Windows DPAPI for the current user account.
pub fn dpapi_protect(plaintext: &[u8], description: &str) -> Win32Result<Vec<u8>> {
    let mut in_buf = plaintext.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(in_buf.len())
            .map_err(|_| Win32Error::InvalidInput("blob too large".to_string()))?,
        pbData: in_buf.as_mut_ptr(),
    };
    let mut entropy_buf = VAULT_ENTROPY.to_vec();
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy_buf.len() as u32,
        pbData: entropy_buf.as_mut_ptr(),
    };
    let desc_wide = to_wide(description);
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    // SAFETY: Valid input/entropy blobs and NUL-terminated description; `out_blob.pbData` is freed via `LocalFree`.
    unsafe {
        CryptProtectData(
            &in_blob,
            PCWSTR(desc_wide.as_ptr()),
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )?;
        let result = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(out_blob.pbData.cast::<c_void>()));
        Ok(result)
    }
}

/// Unwraps a DPAPI-protected blob created by [`dpapi_protect`] for the current Windows user.
pub fn dpapi_unprotect(wrapped: &[u8]) -> Win32Result<Vec<u8>> {
    let mut in_buf = wrapped.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(in_buf.len())
            .map_err(|_| Win32Error::InvalidInput("blob too large".to_string()))?,
        pbData: in_buf.as_mut_ptr(),
    };
    let mut entropy_buf = VAULT_ENTROPY.to_vec();
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy_buf.len() as u32,
        pbData: entropy_buf.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    // SAFETY: Valid input/entropy blobs; `out_blob.pbData` is freed via `LocalFree`.
    unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )?;
        let result = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(out_blob.pbData.cast::<c_void>()));
        Ok(result)
    }
}

struct RoInitGuard {
    should_uninit: bool,
}

impl RoInitGuard {
    fn init_sta() -> Self {
        // SAFETY: `RoInitialize` is thread-local; only uninitialize when initialization succeeded.
        let ok = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.is_ok();
        Self { should_uninit: ok }
    }
}

impl Drop for RoInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Balances the successful `RoInitialize` call on this thread.
            unsafe { RoUninitialize() };
        }
    }
}

struct OwnerDisableGuard {
    owner: HWND,
}

impl OwnerDisableGuard {
    fn new(owner: HWND) -> Self {
        if !owner.0.is_null() {
            // SAFETY: Disables owner window while modal Windows Security verification is active.
            let _ = unsafe { EnableWindow(owner, false) };
        }
        Self { owner }
    }
}

impl Drop for OwnerDisableGuard {
    fn drop(&mut self) {
        if !self.owner.0.is_null() {
            // SAFETY: Re-enables owner window and restores foreground focus when verification ends.
            unsafe {
                let _ = EnableWindow(self.owner, true);
                let _ = SetForegroundWindow(self.owner);
                let _ = SetFocus(self.owner);
            }
        }
    }
}

/// Checks whether Windows Hello / Windows PIN verification is configured for this user.
#[must_use]
pub fn is_windows_pin_available() -> bool {
    let _ro = RoInitGuard::init_sta();
    UserConsentVerifier::CheckAvailabilityAsync()
        .and_then(|op| wait_async_with_pump(&op))
        .is_ok_and(|avail| avail == UserConsentVerifierAvailability::Available)
}

/// Prompts the native Windows Security / Windows Hello (PIN, fingerprint, face, or Windows
/// Password) dialog anchored to `owner` via `IUserConsentVerifierInterop`.
///
/// Disables `owner` while pumping the Win32 message loop so the modal Windows Security prompt
/// stays responsive and prevents re-entrant window actions mid-verification.
pub fn verify_windows_pin(owner: HWND, prompt: &str) -> Win32Result<bool> {
    let _ro = RoInitGuard::init_sta();
    let _owner_guard = OwnerDisableGuard::new(owner);
    let msg = HSTRING::from(prompt);

    let op: IAsyncOperation<UserConsentVerificationResult> = if !owner.0.is_null() {
        let interop: IUserConsentVerifierInterop =
            factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
        // SAFETY: `owner` is a valid top-level HWND; `msg` is a valid `HSTRING`.
        unsafe { interop.RequestVerificationForWindowAsync(owner, &msg) }?
    } else {
        UserConsentVerifier::RequestVerificationAsync(&msg)?
    };

    let result = wait_async_with_pump(&op)?;
    Ok(result == UserConsentVerificationResult::Verified)
}

/// Waits for a WinRT `IAsyncOperation<T>` while pumping Win32 UI messages on an STA thread.
fn wait_async_with_pump<T: windows::core::RuntimeType + 'static>(
    op: &IAsyncOperation<T>,
) -> windows::core::Result<T> {
    // SAFETY: Creates an unnamed manual-reset event closed before returning.
    let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?;
    let event_raw = event.0 as usize;

    let handler = AsyncOperationCompletedHandler::<T>::new(move |_op, _status| {
        // SAFETY: Signals the Win32 event created above; handle remains live until after wait.
        let _ = unsafe { SetEvent(HANDLE(event_raw as *mut _)) };
        Ok(())
    });
    op.SetCompleted(&handler)?;

    let handles = [event];
    loop {
        if op.Status()? != AsyncStatus::Started {
            break;
        }
        // SAFETY: Waits for completion event or any Win32 UI message to keep the STA responsive.
        let wait =
            unsafe { MsgWaitForMultipleObjects(Some(&handles), false, INFINITE, QS_ALLINPUT) };
        if wait == WAIT_OBJECT_0 {
            break;
        }
        let mut msg = MSG::default();
        // SAFETY: Drains pending Win32 messages so Windows Security UI can render and interact.
        while unsafe { PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
    }

    // SAFETY: Closes owned event handle after `op` has completed.
    let _ = unsafe { CloseHandle(event) };
    op.GetResults()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dpapi_protect_unprotect_roundtrip_and_vault_key_wrap() {
        let secret = explorer_core::generate_random_key().expect("random key");
        let wrapped = dpapi_protect(&secret, "OxiPlorer Test Key").expect("dpapi protect");
        assert_ne!(wrapped.as_slice(), secret.as_slice());
        let unwrapped = dpapi_unprotect(&wrapped).expect("dpapi unprotect");
        assert_eq!(unwrapped.as_slice(), secret.as_slice());

        // End-to-end WindowsPin vault lock/unlock using DPAPI-wrapped key
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("pin_secret.txt");
        std::fs::write(&file, b"protected-by-windows-pin").unwrap();

        let vault = explorer_core::lock_to_vault_with_wrapped_key(&file, &secret, &wrapped, true)
            .expect("lock pin vault");
        assert_eq!(
            explorer_core::detect_vault_mode(&vault).expect("detect mode"),
            explorer_core::VaultMode::WindowsPin
        );
        let stored_wrapped = explorer_core::read_vault_wrapped_key(&vault).expect("read wrapped");
        let recovered_vec = dpapi_unprotect(&stored_wrapped).expect("unprotect stored");
        let recovered_key: [u8; 32] = recovered_vec.try_into().expect("32-byte key");

        let out_dir = dir.path().join("unlocked");
        let restored =
            explorer_core::unlock_from_vault_with_key(&vault, &recovered_key, &out_dir, true)
                .expect("unlock pin vault");
        assert_eq!(
            std::fs::read(&restored).unwrap(),
            b"protected-by-windows-pin"
        );
    }
}
