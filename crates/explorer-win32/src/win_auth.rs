//! Windows DPAPI key wrapping (`CryptProtectData` / `CryptUnprotectData`) and interactive
//! Windows Hello consent. Windows handles all interactive verification.

use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;

use windows::core::{factory, HSTRING, PCWSTR};
use windows::Foundation::{AsyncOperationCompletedHandler, IAsyncOperation};
use windows::Security::Credentials::UI::{
    UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
};
use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL, HWND, WAIT_FAILED, WAIT_OBJECT_0};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::System::WinRT::{
    IUserConsentVerifierInterop, RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, PostQuitMessage, TranslateMessage,
    MSG, PM_REMOVE, QS_ALLINPUT, WM_QUIT,
};
use zeroize::{Zeroize, Zeroizing};

use crate::window::to_wide;
use crate::{Win32Error, Win32Result};

const VAULT_ENTROPY: &[u8] = b"OxiPlorer.WindowsPinVault.v1";

/// Wraps `plaintext` (e.g. a 256-bit vault key) using Windows DPAPI for the current user account.
pub fn dpapi_protect(plaintext: &[u8], description: &str) -> Win32Result<Vec<u8>> {
    let mut in_buf = Zeroizing::new(plaintext.to_vec());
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
        let bytes = std::slice::from_raw_parts_mut(out_blob.pbData, out_blob.cbData as usize);
        let result = bytes.to_vec();
        bytes.zeroize();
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
        let bytes = std::slice::from_raw_parts_mut(out_blob.pbData, out_blob.cbData as usize);
        let result = bytes.to_vec();
        bytes.zeroize();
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

/// Checks whether Windows Hello / Windows PIN verification is configured for this user.
#[must_use]
pub fn is_windows_pin_available() -> bool {
    let _ro = RoInitGuard::init_sta();
    UserConsentVerifier::CheckAvailabilityAsync()
        .and_then(|op| wait_async_with_pump(&op))
        .is_ok_and(|avail| avail == UserConsentVerifierAvailability::Available)
}

/// Request Windows Hello consent for the current user only. A cancelled or unavailable
/// verifier never authorizes access to an existing Windows Hello vault.
pub fn verify_windows_pin(owner: HWND, prompt: &str) -> Win32Result<bool> {
    let _ro = RoInitGuard::init_sta();
    let msg = HSTRING::from(prompt);
    let op: IAsyncOperation<UserConsentVerificationResult> = if owner.0.is_null() {
        UserConsentVerifier::RequestVerificationAsync(&msg)?
    } else {
        let interop = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
        // SAFETY: Windows manages the modal UI for this enabled, top-level owner.
        unsafe { interop.RequestVerificationForWindowAsync(owner, &msg) }?
    };
    match wait_async_with_pump(&op)? {
        UserConsentVerificationResult::Verified => Ok(true),
        UserConsentVerificationResult::Canceled => Ok(false),
        result => {
            let reason = match result {
                UserConsentVerificationResult::DeviceBusy => "Windows Hello is busy. Try again.",
                UserConsentVerificationResult::RetriesExhausted => {
                    "Windows Hello retry limit reached."
                }
                UserConsentVerificationResult::DisabledByPolicy => {
                    "Windows Hello is disabled by policy."
                }
                _ => "Windows Hello is not available for this account.",
            };
            Err(Win32Error::InvalidInput(reason.into()))
        }
    }
}

/// Waits for a WinRT `IAsyncOperation<T>` while pumping Win32 UI messages on an STA thread.
fn wait_async_with_pump<T: windows::core::RuntimeType + 'static>(
    op: &IAsyncOperation<T>,
) -> windows::core::Result<T> {
    // Share ownership with the completion callback, including on early errors and cancellation.
    // SAFETY: CreateEventW returns a fresh, owned handle on success.
    let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?;
    let owned = Arc::new(unsafe { OwnedHandle::from_raw_handle(event.0) });
    let signal = Arc::clone(&owned);
    let handler = AsyncOperationCompletedHandler::<T>::new(move |_op, _status| {
        // SAFETY: The callback owns a reference to the event.
        unsafe { SetEvent(HANDLE(signal.as_raw_handle())) }
    });
    op.SetCompleted(&handler)?;
    loop {
        // SAFETY: The event stays alive for this entire STA wait.
        let wait =
            unsafe { MsgWaitForMultipleObjects(Some(&[event]), false, INFINITE, QS_ALLINPUT) };
        if wait == WAIT_OBJECT_0 {
            break;
        }
        if wait == WAIT_FAILED {
            return Err(windows::core::Error::from_win32());
        }
        let mut msg = MSG::default();
        // SAFETY: Dispatch messages on the owning UI thread without eating application shutdown.
        while unsafe { PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                let _ = op.Cancel();
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
                return Err(windows::core::Error::from(
                    windows::Win32::Foundation::E_ABORT,
                ));
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
    }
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
