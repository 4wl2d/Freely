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

#[repr(C, packed(4))]
struct MachTaskBasicInfo {
    virtual_size: u64,
    resident_size: u64,
    resident_size_max: u64,
    user_time: [u32; 2],
    system_time: [u32; 2],
    policy: i32,
    suspend_count: i32,
}

// mach/task_info.h packs both task info structures on 4-byte boundaries.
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
const MACH_TASK_BASIC_INFO: u32 = 20;

extern "C" {
    fn mach_task_self() -> u32;
    fn task_info(
        target_task: u32,
        flavor: u32,
        task_info_out: *mut libc::c_int,
        task_info_out_cnt: *mut u32,
    ) -> i32;
}

pub fn current_process_memory() -> ProcessMemorySnapshot {
    let mut vm = TaskVmInfo::default();
    let mut count = (size_of::<TaskVmInfo>() / size_of::<u32>()) as u32;
    let kr_vm = unsafe {
        task_info(
            mach_task_self(),
            TASK_VM_INFO,
            (&mut vm as *mut TaskVmInfo).cast::<libc::c_int>(),
            &mut count,
        )
    };

    let mut resident = if kr_vm == 0 { vm.resident_size } else { 0 };
    if resident == 0 {
        let mut basic = MachTaskBasicInfo {
            virtual_size: 0,
            resident_size: 0,
            resident_size_max: 0,
            user_time: [0, 0],
            system_time: [0, 0],
            policy: 0,
            suspend_count: 0,
        };
        let mut bcount = (size_of::<MachTaskBasicInfo>() / size_of::<u32>()) as u32;
        let kr_basic = unsafe {
            task_info(
                mach_task_self(),
                MACH_TASK_BASIC_INFO,
                (&mut basic as *mut MachTaskBasicInfo).cast::<libc::c_int>(),
                &mut bcount,
            )
        };
        if kr_basic == 0 {
            resident = basic.resident_size;
        }
    }
    let returned_bytes = count as usize * size_of::<u32>();
    let footprint = if kr_vm == 0
        && returned_bytes >= offset_of!(TaskVmInfo, phys_footprint) + size_of::<u64>()
    {
        vm.phys_footprint
    } else {
        0
    };
    let neural_nofootprint_peak_mib = (kr_vm == 0
        && returned_bytes
            >= offset_of!(TaskVmInfo, ledger_tag_neural_nofootprint_peak) + size_of::<i64>())
    .then(|| vm.ledger_tag_neural_nofootprint_peak as f64 / (1024.0 * 1024.0));
    let has_resident_counters =
        kr_vm == 0 && returned_bytes >= offset_of!(TaskVmInfo, reusable) + size_of::<u64>();
    ProcessMemorySnapshot {
        resident_bytes: resident,
        phys_footprint_bytes: footprint,
        resident_mib: resident as f64 / (1024.0 * 1024.0),
        phys_footprint_mib: footprint as f64 / (1024.0 * 1024.0),
        internal_mib: has_resident_counters.then(|| vm.internal as f64 / (1024.0 * 1024.0)),
        external_mib: has_resident_counters.then(|| vm.external as f64 / (1024.0 * 1024.0)),
        reusable_mib: has_resident_counters.then(|| vm.reusable as f64 / (1024.0 * 1024.0)),
        neural_nofootprint_peak_mib,
    }
}
