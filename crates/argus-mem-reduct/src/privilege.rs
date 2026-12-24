//! Token privilege adjustment required before invoking memory reduction NTAPIs.
//!
//! Mem Reduct v3.5.2 enables exactly two privileges on the current process token:
//! - `SeProfileSingleProcessPrivilege` (LUID `13`)
//! - `SeIncreaseQuotaPrivilege` (LUID `5`)

#[cfg(windows)]
pub(crate) fn enable_required_privileges() -> Vec<String> {
    use windows::Win32::Foundation::{ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW,
        SE_INCREASE_QUOTA_NAME, SE_PRIVILEGE_ENABLED, SE_PROF_SINGLE_PROCESS_NAME,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::PCWSTR;

    use crate::ntapi::OwnedHandle;

    let mut errors = Vec::new();
    let mut raw_token = HANDLE::default();

    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle; `raw_token` is valid stack storage.
    let opened = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut raw_token,
        )
    };
    if let Err(err) = opened {
        errors.push(format!("OpenProcessToken failed: {err}"));
        return errors;
    }

    let Some(token) = OwnedHandle::new(raw_token) else {
        errors.push("OpenProcessToken returned an invalid handle".to_owned());
        return errors;
    };

    let privileges: [(&str, PCWSTR); 2] = [
        ("SeProfileSingleProcessPrivilege", SE_PROF_SINGLE_PROCESS_NAME),
        ("SeIncreaseQuotaPrivilege", SE_INCREASE_QUOTA_NAME),
    ];

    for (label, name) in privileges {
        let mut luid = LUID::default();
        // SAFETY: `name` is a static NUL-terminated UTF-16 constant from `windows`.
        if let Err(err) = unsafe { LookupPrivilegeValueW(PCWSTR::null(), name, &mut luid) } {
            errors.push(format!("LookupPrivilegeValueW({label}) failed: {err}"));
            continue;
        }

        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };

        // SAFETY: `token.0` is an owned handle opened with `TOKEN_ADJUST_PRIVILEGES`;
        // `tp` holds `PrivilegeCount = 1` matching its inline array length.
        if let Err(err) = unsafe { AdjustTokenPrivileges(token.0, false, Some(&tp), 0, None, None) }
        {
            errors.push(format!("AdjustTokenPrivileges({label}) failed: {err}"));
            continue;
        }

        // `AdjustTokenPrivileges` returns success even when the token lacks the privilege;
        // inspect the thread's last error explicitly.
        // SAFETY: reading the thread's last Win32 error has no preconditions.
        let last_err = unsafe { GetLastError() };
        if last_err == ERROR_NOT_ALL_ASSIGNED {
            errors.push(format!(
                "AdjustTokenPrivileges({label}) not assigned (error {})",
                last_err.0
            ));
        }
    }

    errors
}

#[cfg(not(windows))]
pub(crate) fn enable_required_privileges() -> Vec<String> {
    Vec::new()
}
