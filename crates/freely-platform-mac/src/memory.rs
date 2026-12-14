//! Core ML diagnostics need the extended Mach VM counters. The shared
//! diagnostics crate supplies the resident-only fallback on older systems.

use std::mem::{offset_of, size_of};

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct ProcessMemorySnapshot {
    pub resident_bytes: u64,
    pub phys_footprint_bytes: u64,
    pub resident_mib: f64,
    pub phys_footprint_mib: f64,
    pub internal_mib: Option<f64>,
    pub external_mib: Option<f64>,
    pub reusable_mib: Option<f64>,
    pub neural_nofootprint_peak_mib: Option<f64>,
}

// Xcode's mach/task_info.h packs task_vm_info on 4-byte boundaries.
// Fields were appended through revision 7. Never read beyond the count
// returned by the running kernel.
#[repr(C, packed(4))]
#[derive(Default)]
struct TaskVmInfo {
    virtual_size: u64,
    region_count: i32,
    page_size: i32,
    resident_size: u64,
    resident_size_peak: u64,
    device: u64,
    device_peak: u64,
    internal: u64,
    internal_peak: u64,
    external: u64,
    external_peak: u64,
    reusable: u64,
    reusable_peak: u64,
    purgeable_volatile_pmap: u64,
    purgeable_volatile_resident: u64,
    purgeable_volatile_virtual: u64,
    compressed: u64,
    compressed_peak: u64,
    compressed_lifetime: u64,
    phys_footprint: u64,
    min_address: u64,
    max_address: u64,
    ledger_phys_footprint_peak: i64,
    ledger_purgeable_nonvolatile: i64,
    ledger_purgeable_novolatile_compressed: i64,
    ledger_purgeable_volatile: i64,
    ledger_purgeable_volatile_compressed: i64,
    ledger_tag_network_nonvolatile: i64,
    ledger_tag_network_nonvolatile_compressed: i64,
    ledger_tag_network_volatile: i64,
    ledger_tag_network_volatile_compressed: i64,
    ledger_tag_media_footprint: i64,
    ledger_tag_media_footprint_compressed: i64,
    ledger_tag_media_nofootprint: i64,
    ledger_tag_media_nofootprint_compressed: i64,
    ledger_tag_graphics_footprint: i64,
    ledger_tag_graphics_footprint_compressed: i64,
    ledger_tag_graphics_nofootprint: i64,
    ledger_tag_graphics_nofootprint_compressed: i64,
    ledger_tag_neural_footprint: i64,
    ledger_tag_neural_footprint_compressed: i64,
    ledger_tag_neural_nofootprint: i64,
    ledger_tag_neural_nofootprint_compressed: i64,
    limit_bytes_remaining: u64,
    decompressions: i32,
    ledger_swapins: i64,
    ledger_tag_neural_nofootprint_total: i64,
    ledger_tag_neural_nofootprint_peak: i64,
}

const TASK_VM_INFO: u32 = 22;

// Use libSystem's function rather than libc's deprecated global wrapper.
unsafe extern "C" {
    fn mach_task_self() -> libc::mach_port_t;
}

pub fn current_process_memory() -> ProcessMemorySnapshot {
    let mut vm = TaskVmInfo::default();
    let mut count = (size_of::<TaskVmInfo>() / size_of::<u32>()) as u32;
    // SAFETY: task_info writes at most count natural_t units into our packed
    // structure. Failed reads expose no counters to the snapshot conversion.
    let status = unsafe {
        libc::task_info(
            mach_task_self(),
            TASK_VM_INFO,
            (&mut vm as *mut TaskVmInfo).cast(),
            &mut count,
        )
    };
    let returned_bytes = if status == libc::KERN_SUCCESS {
        count as usize * size_of::<u32>()
    } else {
        0
    };
    snapshot(&vm, returned_bytes)
}

fn snapshot(vm: &TaskVmInfo, returned_bytes: usize) -> ProcessMemorySnapshot {
    const MIB: f64 = 1024.0 * 1024.0;
    let resident = if returned_bytes >= offset_of!(TaskVmInfo, resident_size) + size_of::<u64>()
        && vm.resident_size != 0
    {
        vm.resident_size
    } else {
        freely_diag::resident_memory_bytes().unwrap_or(0)
    };
    let footprint = if returned_bytes >= offset_of!(TaskVmInfo, phys_footprint) + size_of::<u64>() {
        vm.phys_footprint
    } else {
        0
    };

    let neural_nofootprint_peak_mib = (returned_bytes
        >= offset_of!(TaskVmInfo, ledger_tag_neural_nofootprint_peak) + size_of::<i64>())
    .then(|| vm.ledger_tag_neural_nofootprint_peak as f64 / MIB);
    let has_resident_counters =
        returned_bytes >= offset_of!(TaskVmInfo, reusable) + size_of::<u64>();
    ProcessMemorySnapshot {
        resident_bytes: resident,
        phys_footprint_bytes: footprint,
        resident_mib: resident as f64 / MIB,
        phys_footprint_mib: footprint as f64 / MIB,
        internal_mib: has_resident_counters.then(|| vm.internal as f64 / MIB),
        external_mib: has_resident_counters.then(|| vm.external as f64 / MIB),
        reusable_mib: has_resident_counters.then(|| vm.reusable as f64 / MIB),
        neural_nofootprint_peak_mib,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_vm_info_does_not_report_missing_fields_as_measurements() {
        let vm = TaskVmInfo {
            resident_size: 2 * 1024 * 1024,
            phys_footprint: 1024 * 1024,
            ledger_tag_neural_nofootprint_peak: 4 * 1024 * 1024,
            ..TaskVmInfo::default()
        };
        let old = snapshot(&vm, offset_of!(TaskVmInfo, phys_footprint));
        assert_eq!(old.resident_mib, 2.0);
        assert_eq!(old.phys_footprint_bytes, 0);
        assert_eq!(old.neural_nofootprint_peak_mib, None);
        let full = snapshot(&vm, size_of::<TaskVmInfo>());
        assert_eq!(full.phys_footprint_mib, 1.0);
        assert_eq!(full.neural_nofootprint_peak_mib, Some(4.0));
    }

    #[test]
    fn failed_vm_query_uses_only_the_basic_resident_counter() {
        let fallback = snapshot(&TaskVmInfo::default(), 0);
        assert!(fallback.resident_bytes > 0);
        assert_eq!(fallback.internal_mib, None);
        assert_eq!(fallback.external_mib, None);
        assert_eq!(fallback.reusable_mib, None);
        assert_eq!(fallback.neural_nofootprint_peak_mib, None);
    }
}
