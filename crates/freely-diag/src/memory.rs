//! Snapshot the current process only. Failures remain absent in reports so a
//! missing measurement cannot be mistaken for a zero-byte sample.

/// Resident set size in bytes when supported by the current platform.
#[cfg(target_os = "macos")]
pub fn resident_memory_bytes() -> Option<u64> {
    use std::mem::MaybeUninit;

    // libSystem exports the function. The libc crate only wraps the deprecated
    // mach_task_self_ global, while still providing the task_info ABI types.
    unsafe extern "C" {
        fn mach_task_self() -> libc::mach_port_t;
    }

    let mut info = MaybeUninit::<libc::mach_task_basic_info>::uninit();
    let mut count = libc::MACH_TASK_BASIC_INFO_COUNT;
    // SAFETY: task_info receives the Mach ABI structure and its capacity in
    // natural_t units. Only read it after a successful, complete response.
    unsafe {
        let result = libc::task_info(
            mach_task_self(),
            libc::MACH_TASK_BASIC_INFO,
            info.as_mut_ptr().cast(),
            &mut count,
        );
        if result != libc::KERN_SUCCESS || count != libc::MACH_TASK_BASIC_INFO_COUNT {
            return None;
        }
        Some(info.assume_init().resident_size)
    }
}

#[cfg(not(target_os = "macos"))]
pub fn resident_memory_bytes() -> Option<u64> {
    None
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn current_process_has_a_positive_resident_set() {
        assert!(super::resident_memory_bytes().is_some_and(|bytes| bytes > 0));
    }
}
