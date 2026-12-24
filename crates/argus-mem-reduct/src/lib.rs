//! Stateless Windows memory reduction engine matching Mem Reduct v3.5.2.
//!
//! All host metadata (OS version and fixed volume list) must be supplied by the
//! caller via [`CleanContext`]. This crate performs no system state queries,
//! disk enumeration, memory monitoring, or background polling.

mod cleaner;
mod ntapi;
mod privilege;

pub use cleaner::{
    CleanContext, CleanExecutionResult, CleanMask, StepResult, execute_clean, is_privilege_error,
    normalize_volume_path,
};
pub use ntapi::{
    MEMORY_EMPTY_WORKING_SETS, MEMORY_FLUSH_MODIFIED_LIST,
    MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST, MEMORY_PURGE_STANDBY_LIST,
    MemoryCombineInformationEx, STATUS_ACCESS_DENIED, STATUS_INVALID_INFO_CLASS,
    STATUS_PRIVILEGE_NOT_HELD, STATUS_SUCCESS, STATUS_UNSUCCESSFUL, SYSTEM_FILE_CACHE_INFORMATION,
    SYSTEM_COMBINE_PHYSICAL_MEMORY_INFORMATION, SYSTEM_FILE_CACHE_INFORMATION_EX,
    SYSTEM_MEMORY_LIST_INFORMATION, SYSTEM_REGISTRY_RECONCILIATION_INFORMATION,
    SystemFileCacheInformation,
};

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::mem::{offset_of, size_of};

    use super::*;
    use crate::cleaner::{CleanBackend, execute_clean_with_backend};

    #[derive(Default)]
    struct MockBackend {
        calls: RefCell<Vec<String>>,
        privilege_errors: Vec<String>,
        memory_list_status: i32,
        file_cache_status: i32,
        registry_status: i32,
        combine_status: i32,
        failing_volumes: Vec<(String, u32)>,
    }

    impl CleanBackend for MockBackend {
        fn enable_privileges(&self) -> Vec<String> {
            self.calls.borrow_mut().push("enable_privileges".to_owned());
            self.privilege_errors.clone()
        }

        fn set_memory_list(&self, command: u32) -> i32 {
            self.calls
                .borrow_mut()
                .push(format!("memory_list:{command}"));
            self.memory_list_status
        }

        fn flush_system_file_cache(&self) -> i32 {
            self.calls.borrow_mut().push("file_cache".to_owned());
            self.file_cache_status
        }

        fn flush_volume(&self, volume_device_path: &str) -> Result<(), u32> {
            self.calls
                .borrow_mut()
                .push(format!("flush_volume:{volume_device_path}"));
            if let Some((_, err)) = self
                .failing_volumes
                .iter()
                .find(|(path, _)| path.eq_ignore_ascii_case(volume_device_path))
            {
                Err(*err)
            } else {
                Ok(())
            }
        }

        fn reconcile_registry_cache(&self) -> i32 {
            self.calls.borrow_mut().push("registry_cache".to_owned());
            self.registry_status
        }

        fn combine_physical_memory(&self) -> i32 {
            self.calls.borrow_mut().push("combine_memory".to_owned());
            self.combine_status
        }
    }

    #[test]
    fn default_mask_matches_balanced_profile() {
        assert_eq!(CleanMask::DEFAULT.bits(), 0x67);
        assert_eq!(CleanMask::default(), CleanMask::DEFAULT);
        assert!(CleanMask::DEFAULT.contains(CleanMask::WORKING_SET));
        assert!(CleanMask::DEFAULT.contains(CleanMask::SYSTEM_FILE_CACHE));
        assert!(CleanMask::DEFAULT.contains(CleanMask::STANDBY_PRIORITY0_LIST));
        assert!(CleanMask::DEFAULT.contains(CleanMask::REGISTRY_CACHE));
        assert!(CleanMask::DEFAULT.contains(CleanMask::COMBINE_MEMORY_LISTS));
        assert!(!CleanMask::DEFAULT.contains(CleanMask::STANDBY_LIST));
        assert!(!CleanMask::DEFAULT.contains(CleanMask::MODIFIED_LIST));
        assert!(!CleanMask::DEFAULT.contains(CleanMask::MODIFIED_FILE_CACHE));
    }

    #[test]
    fn serde_round_trip_for_public_types() {
        let result = CleanExecutionResult {
            elapsed_ms: 42,
            privilege_errors: vec!["sample".to_owned()],
            steps: vec![
                StepResult {
                    item: CleanMask::DEFAULT,
                    ntstatus: STATUS_SUCCESS,
                    win32_error: None,
                    skipped: false,
                    detail: None,
                },
                StepResult {
                    item: CleanMask::STANDBY_PRIORITY0_LIST,
                    ntstatus: STATUS_SUCCESS,
                    win32_error: None,
                    skipped: true,
                    detail: Some("covered by STANDBY_LIST".to_owned()),
                },
            ],
        };
        let json = serde_json::to_string(&result).expect("serialize");
        let parsed: CleanExecutionResult = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, result);
    }

    #[test]
    fn normalize_volume_path_handles_valid_and_invalid_inputs() {
        assert_eq!(normalize_volume_path("C").as_deref(), Some(r"\\.\C:"));
        assert_eq!(normalize_volume_path(" c: ").as_deref(), Some(r"\\.\C:"));
        assert_eq!(normalize_volume_path(r"C:\").as_deref(), Some(r"\\.\C:"));
        assert_eq!(normalize_volume_path("d:/").as_deref(), Some(r"\\.\D:"));
        assert_eq!(
            normalize_volume_path(r"\\.\e:").as_deref(),
            Some(r"\\.\E:")
        );
        assert_eq!(
            normalize_volume_path(r"\\.\e:\").as_deref(),
            Some(r"\\.\E:")
        );
        assert_eq!(
            normalize_volume_path(r"\\?\f:\").as_deref(),
            Some(r"\\.\F:")
        );
        assert_eq!(
            normalize_volume_path(r"\\?\Volume{12345678-1234-1234-1234-1234567890ab}\").as_deref(),
            Some(r"\\?\Volume{12345678-1234-1234-1234-1234567890ab}")
        );

        assert_eq!(normalize_volume_path(""), None);
        assert_eq!(normalize_volume_path("   "), None);
        assert_eq!(normalize_volume_path("1:"), None);
        assert_eq!(normalize_volume_path(r"C:\Windows"), None);
        assert_eq!(normalize_volume_path(r"\\server\share"), None);
        assert_eq!(normalize_volume_path(r"\\?\Volume{invalid}"), None);
    }

    #[test]
    fn struct_layouts_match_windows_abi() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<SystemFileCacheInformation>(), 0x40);
            assert_eq!(offset_of!(SystemFileCacheInformation, minimum_working_set), 0x18);
            assert_eq!(offset_of!(SystemFileCacheInformation, maximum_working_set), 0x20);
            assert_eq!(size_of::<MemoryCombineInformationEx>(), 0x18);
        }
        #[cfg(target_pointer_width = "32")]
        {
            assert_eq!(size_of::<SystemFileCacheInformation>(), 0x24);
            assert_eq!(offset_of!(SystemFileCacheInformation, minimum_working_set), 0x0C);
            assert_eq!(offset_of!(SystemFileCacheInformation, maximum_working_set), 0x10);
            assert_eq!(size_of::<MemoryCombineInformationEx>(), 0x0C);
        }

        let flush = SystemFileCacheInformation::flush_request();
        assert_eq!(flush.minimum_working_set, usize::MAX);
        assert_eq!(flush.maximum_working_set, usize::MAX);
        assert_eq!(flush.current_size, 0);
        assert_eq!(flush.flags, 0);
    }

    #[test]
    fn standby_list_skips_low_priority_standby_list() {
        let backend = MockBackend::default();
        let ctx = CleanContext {
            os_major: 10,
            os_minor: 0,
            os_build: 22631,
            fixed_volumes: &[],
        };
        let mask = CleanMask::STANDBY_LIST | CleanMask::STANDBY_PRIORITY0_LIST;
        let res = execute_clean_with_backend(mask, &ctx, &backend);

        assert_eq!(res.steps.len(), 2);
        assert_eq!(res.steps[0].item, CleanMask::STANDBY_LIST);
        assert!(!res.steps[0].skipped);
        assert_eq!(res.steps[1].item, CleanMask::STANDBY_PRIORITY0_LIST);
        assert!(res.steps[1].skipped);
        assert_eq!(
            *backend.calls.borrow(),
            vec!["enable_privileges", "memory_list:4"]
        );
    }

    #[test]
    fn os_version_gates_registry_and_combine_steps() {
        let mask = CleanMask::REGISTRY_CACHE | CleanMask::COMBINE_MEMORY_LISTS;
        let cases = [
            (6, 1, 7601, true, true),
            (6, 2, 9200, true, true),
            (6, 3, 9600, false, true),
            (10, 0, 19045, false, false),
        ];

        for (major, minor, build, skip_reg, skip_combine) in cases {
            let backend = MockBackend::default();
            let ctx = CleanContext {
                os_major: major,
                os_minor: minor,
                os_build: build,
                fixed_volumes: &[],
            };
            let res = execute_clean_with_backend(mask, &ctx, &backend);
            assert_eq!(res.steps.len(), 2);
            assert_eq!(res.steps[0].item, CleanMask::REGISTRY_CACHE);
            assert_eq!(res.steps[0].skipped, skip_reg);
            assert_eq!(res.steps[1].item, CleanMask::COMBINE_MEMORY_LISTS);
            assert_eq!(res.steps[1].skipped, skip_combine);
        }
    }

    #[test]
    fn modified_file_cache_skips_empty_and_deduplicates_volumes() {
        let backend_empty = MockBackend::default();
        let ctx_empty = CleanContext {
            os_major: 10,
            os_minor: 0,
            os_build: 22631,
            fixed_volumes: &[],
        };
        let res_empty =
            execute_clean_with_backend(CleanMask::MODIFIED_FILE_CACHE, &ctx_empty, &backend_empty);
        assert_eq!(res_empty.steps.len(), 1);
        assert!(res_empty.steps[0].skipped);
        assert_eq!(
            *backend_empty.calls.borrow(),
            vec!["enable_privileges"]
        );

        let backend_dedup = MockBackend::default();
        let vols = vec![
            "c:".to_owned(),
            r"C:\".to_owned(),
            "d:/".to_owned(),
            r"C:\Windows".to_owned(),
        ];
        let ctx_dedup = CleanContext {
            os_major: 10,
            os_minor: 0,
            os_build: 22631,
            fixed_volumes: &vols,
        };
        let res_dedup =
            execute_clean_with_backend(CleanMask::MODIFIED_FILE_CACHE, &ctx_dedup, &backend_dedup);
        assert!(!res_dedup.steps[0].skipped);
        assert_eq!(res_dedup.steps[0].ntstatus, STATUS_SUCCESS);
        assert_eq!(
            *backend_dedup.calls.borrow(),
            vec![
                "enable_privileges",
                r"flush_volume:\\.\C:",
                r"flush_volume:\\.\D:",
            ]
        );
    }

    #[test]
    fn executes_all_eight_items_in_expected_order() {
        let backend = MockBackend::default();
        let vols = vec!["C:".to_owned()];
        let ctx = CleanContext {
            os_major: 10,
            os_minor: 0,
            os_build: 26100,
            fixed_volumes: &vols,
        };
        let res = execute_clean_with_backend(CleanMask::all(), &ctx, &backend);
        let items: Vec<CleanMask> = res.steps.iter().map(|s| s.item).collect();
        assert_eq!(
            items,
            vec![
                CleanMask::WORKING_SET,
                CleanMask::SYSTEM_FILE_CACHE,
                CleanMask::MODIFIED_FILE_CACHE,
                CleanMask::MODIFIED_LIST,
                CleanMask::STANDBY_LIST,
                CleanMask::STANDBY_PRIORITY0_LIST,
                CleanMask::REGISTRY_CACHE,
                CleanMask::COMBINE_MEMORY_LISTS,
            ]
        );
        assert_eq!(
            *backend.calls.borrow(),
            vec![
                "enable_privileges",
                "memory_list:2",
                "file_cache",
                r"flush_volume:\\.\C:",
                "memory_list:3",
                "memory_list:4",
                "registry_cache",
                "combine_memory",
            ]
        );
    }

    #[test]
    fn empty_mask_skips_privilege_adjustment() {
        let backend = MockBackend::default();
        let ctx = CleanContext {
            os_major: 10,
            os_minor: 0,
            os_build: 22631,
            fixed_volumes: &[],
        };
        let res = execute_clean_with_backend(CleanMask::empty(), &ctx, &backend);
        assert!(res.steps.is_empty());
        assert!(res.privilege_errors.is_empty());
        assert!(backend.calls.borrow().is_empty());
    }

    #[test]
    fn privilege_error_detection_handles_ntstatus_and_win32_codes() {
        let make = |ntstatus, win32_error, skipped| CleanExecutionResult {
            elapsed_ms: 0,
            privilege_errors: Vec::new(),
            steps: vec![StepResult {
                item: CleanMask::WORKING_SET,
                ntstatus,
                win32_error,
                skipped,
                detail: None,
            }],
        };

        assert!(is_privilege_error(&make(
            STATUS_PRIVILEGE_NOT_HELD,
            None,
            false
        )));
        assert!(is_privilege_error(&make(STATUS_ACCESS_DENIED, None, false)));
        assert!(is_privilege_error(&make(STATUS_UNSUCCESSFUL, Some(5), false)));
        assert!(is_privilege_error(&make(
            STATUS_UNSUCCESSFUL,
            Some(1314),
            false
        )));
        assert!(!is_privilege_error(&make(
            STATUS_PRIVILEGE_NOT_HELD,
            None,
            true
        )));
        assert!(!is_privilege_error(&make(
            STATUS_INVALID_INFO_CLASS,
            None,
            false
        )));
        assert!(!is_privilege_error(&make(STATUS_SUCCESS, None, false)));
    }
}
