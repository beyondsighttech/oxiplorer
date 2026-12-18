//! UWP/MSIX `FOLDERID_AppsFolder` enumeration & activation plus Win32 Start Menu / Taskbar seeds.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use explorer_core::{AppEntry, AppTarget, PinnedApp};
use windows::core::{Interface, GUID, PCWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_LOCAL_SERVER};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, BHID_EnumItems, FOLDERID_AppsFolder,
    IApplicationActivationManager, IEnumShellItems, IShellItem, IShellItem2, SHGetKnownFolderItem,
    AO_NONE, KF_FLAG_DEFAULT,
};

const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c_2855_9f79_4b39_a8d0_e1d4_2de1_d5f3),
    pid: 5,
};

const PKEY_ITEM_NAME_DISPLAY: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xb725_f130_47ef_101a_a5f1_0260_8c9e_ebac),
    pid: 10,
};

use crate::window::to_wide;
use crate::Win32Result;

/// Enumerates installed packaged UWP/MSIX applications from `FOLDERID_AppsFolder`.
#[must_use]
pub fn enumerate_uwp_apps() -> Vec<AppEntry> {
    let mut apps = Vec::new();
    // SAFETY: Standard Shell known-folder COM query on STA thread.
    let Ok(folder_item) = (unsafe {
        SHGetKnownFolderItem::<_, IShellItem>(
            &FOLDERID_AppsFolder,
            KF_FLAG_DEFAULT,
            HANDLE::default(),
        )
    }) else {
        return apps;
    };
    // SAFETY: Binds `IEnumShellItems` handler on `FOLDERID_AppsFolder`.
    let Ok(enumerator) =
        (unsafe { folder_item.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) })
    else {
        return apps;
    };

    let mut seen = HashSet::new();
    loop {
        let mut batch = [None];
        let mut fetched = 0u32;
        // SAFETY: Fetches one `IShellItem` at a time from the enumerator.
        let res = unsafe { enumerator.Next(&mut batch, Some(&mut fetched)) };
        if res.is_err() || fetched == 0 {
            break;
        }
        let Some(item) = batch[0].take() else {
            break;
        };
        let Ok(item2) = item.cast::<IShellItem2>() else {
            continue;
        };
        let Some(aumid) = get_prop_string(&item2, &PKEY_APP_USER_MODEL_ID) else {
            continue;
        };
        if aumid.is_empty() || !seen.insert(aumid.to_ascii_lowercase()) {
            continue;
        }
        let display_name = get_prop_string(&item2, &PKEY_ITEM_NAME_DISPLAY)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| aumid.clone());
        let keywords = aumid.clone();
        apps.push(AppEntry {
            display_name,
            target: AppTarget::UwpAumid(aumid),
            keywords,
            is_uwp: true,
        });
    }
    apps
}

/// Launches a packaged UWP/MSIX application by AUMID via `IApplicationActivationManager`.
pub fn activate_uwp_app(aumid: &str) -> Win32Result<u32> {
    // SAFETY: Creates out-of-proc `ApplicationActivationManager` COM server.
    let mgr: IApplicationActivationManager =
        unsafe { CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER) }?;
    let wide = to_wide(aumid);
    // SAFETY: `wide` is NUL-terminated UTF-16 AUMID.
    let pid = unsafe { mgr.ActivateApplication(PCWSTR(wide.as_ptr()), PCWSTR::null(), AO_NONE) }?;
    Ok(pid)
}

/// Enumerates `.lnk` and `.exe` shortcuts from User and Common Start Menu `Programs` folders.
#[must_use]
pub fn enumerate_start_menu_shortcuts() -> Vec<AppEntry> {
    let mut roots = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        roots.push(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Some(progdata) = std::env::var_os("ProgramData") {
        roots.push(
            PathBuf::from(progdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }

    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        collect_shortcuts_recursive(&root, 0, &mut seen, &mut entries);
    }
    entries
}

/// Reads existing Windows Taskbar pinned `.lnk` shortcuts as initial seed pins for first run.
#[must_use]
pub fn enumerate_taskbar_pinned_seed() -> Vec<PinnedApp> {
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return Vec::new();
    };
    let dir = PathBuf::from(appdata)
        .join("Microsoft")
        .join("Internet Explorer")
        .join("Quick Launch")
        .join("User Pinned")
        .join("TaskBar");
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut pins = Vec::new();
    for entry in rd.filter_map(Result::ok) {
        let path = entry.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            let name = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !name.is_empty() {
                pins.push(PinnedApp {
                    name,
                    target: AppTarget::Win32Path(path),
                });
            }
        }
    }
    pins
}

fn collect_shortcuts_recursive(
    dir: &Path,
    depth: u8,
    seen: &mut HashSet<String>,
    out: &mut Vec<AppEntry>,
) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() && !ft.is_symlink() {
            collect_shortcuts_recursive(&path, depth + 1, seen, out);
            continue;
        }
        let is_launchable = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("exe"));
        if !is_launchable {
            continue;
        }
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
            continue;
        };
        if stem.is_empty() || !seen.insert(stem.to_ascii_lowercase()) {
            continue;
        }
        let parent_kw = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        out.push(AppEntry {
            display_name: stem,
            target: AppTarget::Win32Path(path),
            keywords: parent_kw,
            is_uwp: false,
        });
    }
}

fn get_prop_string(
    item: &IShellItem2,
    key: &windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY,
) -> Option<String> {
    // SAFETY: `GetString` allocates a CoTaskMem UTF-16 string freed immediately below.
    let pwstr = unsafe { item.GetString(key) }.ok()?;
    // SAFETY: `pwstr` is valid NUL-terminated UTF-16 returned by `IShellItem2`.
    let text = unsafe { pwstr.to_string() }.ok();
    // SAFETY: Frees CoTaskMem string allocated by `GetString`.
    unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
    text
}
