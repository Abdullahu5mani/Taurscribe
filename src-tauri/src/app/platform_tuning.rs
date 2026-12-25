//! Platform-specific CPU and thread performance tuning.
//!
//! On Windows, provides thread affinity pinning (`SetThreadAffinityMask`) for Intel hybrid
//! architecture (Alder Lake / Raptor Lake / Arrow Lake) performance cores (P-cores),
//! elevated thread priority (`THREAD_PRIORITY_ABOVE_NORMAL`), and disabling of
//! EcoQoS power throttling (`ThreadPowerThrottling`).
//!
//! On non-Windows platforms (macOS, Linux), operations safely degrade to no-ops.

/// Hybrid CPU topology description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HybridCpuTopology {
    /// True if the CPU possesses heterogeneous cores (e.g. Intel P-cores and E-cores).
    pub is_hybrid: bool,
    /// Bitmask for Performance Cores (P-cores) if hybrid, or None if homogeneous.
    pub p_core_affinity_mask: Option<usize>,
    /// Number of identified P-cores.
    pub p_core_count: usize,
    /// Number of identified E-cores.
    pub e_core_count: usize,
    /// Total number of physical cores discovered.
    pub total_cores: usize,
}

/// Pure algorithmic core for computing P-core affinity mask from core records.
///
/// Each core record is `(efficiency_class, affinity_mask)`.
/// Returns `Some(p_core_mask)` if heterogeneous classes are found, or `None` if homogeneous.
pub fn compute_hybrid_p_core_mask(cores: &[(u8, usize)]) -> Option<usize> {
    if cores.is_empty() {
        return None;
    }

    let max_eff = cores.iter().map(|(eff, _)| *eff).max().unwrap_or(0);
    let min_eff = cores.iter().map(|(eff, _)| *eff).min().unwrap_or(0);

    // If all cores share the same efficiency class, this CPU is homogeneous (e.g. AMD Ryzen, older Intel).
    // Do not restrict thread affinity.
    if max_eff <= min_eff {
        return None;
    }

    let mut p_mask = 0usize;
    for (eff, mask) in cores {
        if *eff == max_eff {
            p_mask |= *mask;
        }
    }

    if p_mask == 0 {
        None
    } else {
        Some(p_mask)
    }
}

/// Analyzes a slice of core records `(efficiency_class, affinity_mask)` and returns topology details.
pub fn compute_topology_from_cores(cores: &[(u8, usize)]) -> Option<HybridCpuTopology> {
    if cores.is_empty() {
        return None;
    }

    let max_eff = cores.iter().map(|(eff, _)| *eff).max().unwrap_or(0);
    let min_eff = cores.iter().map(|(eff, _)| *eff).min().unwrap_or(0);
    let is_hybrid = max_eff > min_eff;

    let mut p_mask = 0usize;
    let mut p_count = 0usize;
    let mut e_count = 0usize;

    for (eff, mask) in cores {
        if is_hybrid && *eff == max_eff {
            p_mask |= *mask;
            p_count += 1;
        } else if is_hybrid {
            e_count += 1;
        } else {
            p_count += 1;
        }
    }

    Some(HybridCpuTopology {
        is_hybrid,
        p_core_affinity_mask: if is_hybrid && p_mask != 0 { Some(p_mask) } else { None },
        p_core_count: if is_hybrid { p_count } else { cores.len() },
        e_core_count: if is_hybrid { e_count } else { 0 },
        total_cores: cores.len(),
    })
}
/// Bytes a RelationProcessorCore record needs before GroupMask[0] can be read:
/// the 8-byte header, PROCESSOR_RELATIONSHIP's 24-byte head, then
/// GroupMask[0].Mask (a KAFFINITY, pointer-sized) and GroupMask[0].Group (u16).
pub const MIN_CORE_RECORD: usize = 32 + std::mem::size_of::<usize>() + 2;

/// Serializes or parses raw binary buffer representation of Windows `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` records.
pub fn parse_processor_info_bytes(buffer: &[u8]) -> Option<Vec<(u8, usize)>> {
    let mut offset = 0usize;
    let mut cores = Vec::new();

    while offset + 8 <= buffer.len() {
        let rel = u32::from_ne_bytes(buffer[offset..offset + 4].try_into().ok()?);
        let size = u32::from_ne_bytes(buffer[offset + 4..offset + 8].try_into().ok()?) as usize;
        // A record smaller than its own header, or running past the buffer,
        // means the rest can't be trusted: stop rather than slide mid-record.
        let Some(end) = offset.checked_add(size).filter(|&end| size >= 8 && end <= buffer.len()) else {
            break;
        };
        let record = &buffer[offset..end];

        // RelationProcessorCore = 0; every field read lies inside this record.
        if rel == 0 && size >= MIN_CORE_RECORD {
            let eff = record[9];
            let group_count = u16::from_ne_bytes(record[30..32].try_into().ok()?);
            if group_count > 0 {
                let mask_end = 32 + std::mem::size_of::<usize>();
                let mask = usize::from_ne_bytes(record[32..mask_end].try_into().ok()?);
                let group = u16::from_ne_bytes(record[mask_end..mask_end + 2].try_into().ok()?);
                cores.push((eff, group, mask));
            }
        }
        offset = end;
    }

    single_group_cores(cores)
}

/// `(efficiency_class, mask)` per core when every core is in one processor
/// group, else None. An affinity mask only addresses one group: ORing masks
/// from several groups (machines with more than 64 logical CPUs) would pin
/// the thread to the wrong CPUs of whichever group it runs in.
pub fn single_group_cores(cores: Vec<(u8, u16, usize)>) -> Option<Vec<(u8, usize)>> {
    let first_group = cores.first()?.1;
    if cores.iter().any(|&(_, group, _)| group != first_group) {
        log::info!("[PERF] CPU cores span several processor groups; skipping P-core pinning");
        return None;
    }
    Some(cores.into_iter().map(|(eff, _, mask)| (eff, mask)).collect())
}

/// Helper to synthesize a raw binary buffer for a processor core record.
pub fn build_synthetic_core_record(efficiency_class: u8, mask: usize) -> Vec<u8> {
    build_synthetic_core_record_in_group(efficiency_class, mask, 0)
}

/// Same, with GroupMask[0].Group set to `group`.
pub fn build_synthetic_core_record_in_group(efficiency_class: u8, mask: usize, group: u16) -> Vec<u8> {
    let mut rec = Vec::with_capacity(48);
    rec.extend_from_slice(&0u32.to_ne_bytes()); // RelationProcessorCore = 0
    let size = (32 + std::mem::size_of::<usize>() + 8) as u32;
    rec.extend_from_slice(&size.to_ne_bytes()); // Size
    rec.push(0u8); // Flags
    rec.push(efficiency_class); // EfficiencyClass
    rec.extend_from_slice(&[0u8; 20]); // Reserved[20]
    rec.extend_from_slice(&1u16.to_ne_bytes()); // GroupCount = 1
    rec.extend_from_slice(&mask.to_ne_bytes()); // GroupMask[0].Mask
    rec.extend_from_slice(&group.to_ne_bytes()); // Group
    rec.extend_from_slice(&[0u8; 6]); // Reserved2[3]
    rec
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::*;
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadAffinityMask, SetThreadInformation, SetThreadPriority, ThreadPowerThrottling,
        THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_ABOVE_NORMAL,
    };

    /// Queries Windows system information for all physical core relationships.
    ///
    /// Returns a list of `(EfficiencyClass, AffinityMask)` tuples.
    pub fn query_logical_processor_cores() -> Option<Vec<(u8, usize)>> {
        unsafe {
            let mut length: u32 = 0;
            let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut length);
            if length == 0 {
                return None;
            }

            // u64 words so the records start 8-byte aligned, as the struct needs.
            let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
            let p_info = buffer.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;

            if GetLogicalProcessorInformationEx(RelationProcessorCore, Some(p_info), &mut length).is_err() {
                return None;
            }

            let bytes = (length as usize).min(buffer.len() * 8);
            let base = buffer.as_ptr() as *const u8;
            let mut offset = 0usize;
            let mut cores = Vec::new();
            // Relationship (u32) + Size (u32) open every record.
            const HEADER: usize = 8;

            // Records are variable length (a core's is shorter than the full
            // struct), so read fields through raw pointers, never a reference
            // to the whole struct, and only within the record's own Size.
            while offset + HEADER <= bytes {
                let p = base.add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;
                // SAFETY: the header lies inside the buffer (loop condition);
                // read_unaligned needs no alignment.
                let size = std::ptr::addr_of!((*p).Size).read_unaligned() as usize;
                let relationship = std::ptr::addr_of!((*p).Relationship).read_unaligned();
                if size < HEADER || offset + size > bytes {
                    break;
                }
                // Only a record whose own Size covers GroupMask[0] is read: a
                // truncated one would put those reads in the next record.
                if relationship == RelationProcessorCore && size >= MIN_CORE_RECORD {
                    // SAFETY: Size (checked above) covers the PROCESSOR_RELATIONSHIP
                    // head and GroupMask[0], all inside the buffer.
                    let proc = std::ptr::addr_of!((*p).Anonymous.Processor);
                    let eff = std::ptr::addr_of!((*proc).EfficiencyClass).read_unaligned();
                    let groups = std::ptr::addr_of!((*proc).GroupCount).read_unaligned();
                    if groups > 0 {
                        let mask = std::ptr::addr_of!((*proc).GroupMask[0].Mask).read_unaligned();
                        let group = std::ptr::addr_of!((*proc).GroupMask[0].Group).read_unaligned();
                        cores.push((eff, group, mask));
                    }
                }
                offset += size;
            }

            single_group_cores(cores)
        }
    }

    /// Queries the P-core affinity mask for Windows hybrid processors.
    ///
    /// Returns `Some(mask)` if running on a hybrid CPU (e.g. Alder Lake, Raptor Lake),
    /// or `None` on homogeneous CPUs or if detection fails.
    pub fn get_performance_core_affinity_mask() -> Option<usize> {
        let cores = query_logical_processor_cores()?;
        compute_hybrid_p_core_mask(&cores)
    }

    /// Applies thread performance optimizations to the calling thread:
    /// 1. Pins affinity to Intel P-cores on hybrid architectures to avoid E-core latency stalls.
    /// 2. Sets thread priority to `THREAD_PRIORITY_ABOVE_NORMAL`.
    /// 3. Disables Windows EcoQoS power throttling (`ThreadPowerThrottling`).
    pub fn apply_thread_performance_affinity() {
        unsafe {
            let thread = GetCurrentThread();

            // 1. Thread affinity pinning (if hybrid CPU detected)
            if let Some(mask) = get_performance_core_affinity_mask() {
                let prev_mask = SetThreadAffinityMask(thread, mask);
                if prev_mask == 0 {
                    log::warn!(
                        "[WARN] SetThreadAffinityMask({mask:#x}) failed: {:?}",
                        windows::core::Error::from_win32()
                    );
                } else {
                    log::info!(
                        "[PERF] Windows P-core thread affinity applied (mask={:#x}, previous={:#x})",
                        mask,
                        prev_mask
                    );
                }
            }

            // 2. Thread priority elevation
            if let Err(e) = SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL) {
                log::warn!("[WARN] Failed to set thread priority ABOVE_NORMAL: {:?}", e);
            } else {
                log::info!("[PERF] Windows thread priority set to ABOVE_NORMAL");
            }

            // 3. Disable EcoQoS power throttling
            if disable_power_throttling() {
                log::info!("[PERF] Windows EcoQoS power throttling disabled for worker thread");
            }
        }
    }

    /// For the calling thread.
    fn disable_power_throttling() -> bool {
        let mut throttle = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let res = unsafe {
            SetThreadInformation(
                GetCurrentThread(),
                ThreadPowerThrottling,
                &mut throttle as *mut _ as *const _,
                std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
            )
        };
        if let Err(e) = &res {
            log::warn!("[WARN] Failed to disable Windows thread power throttling: {:?}", e);
        }
        res.is_ok()
    }

    /// Background inference (a meeting's processing, files, imports, the live
    /// catch-up) isn't throttled by EcoQoS, without the priority boost and
    /// P-core pinning that would make it compete with a dictation (audit F23).
    pub fn keep_background_inference_at_speed() {
        disable_power_throttling();
    }

    /// Puts the whole process back at normal CPU and memory priority when it
    /// was started lower. Task Scheduler starts programs at BelowNormal with low
    /// memory priority, and then a model's small reads ran at ~90 MB/s instead
    /// of ~1.4 GB/s: Cohere Transcribe took 28 s to load on an RTX 4070 laptop
    /// instead of ~2.5 s. A higher priority someone chose is left alone.
    pub fn restore_normal_process_priority() {
        use windows::Win32::System::Threading::{
            GetCurrentProcess, GetPriorityClass, ProcessMemoryPriority, SetPriorityClass, SetProcessInformation,
            BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_NORMAL,
            NORMAL_PRIORITY_CLASS,
        };
        unsafe {
            let process = GetCurrentProcess();
            let class = GetPriorityClass(process);
            if class != BELOW_NORMAL_PRIORITY_CLASS.0 && class != IDLE_PRIORITY_CLASS.0 {
                return;
            }
            let was = if class == IDLE_PRIORITY_CLASS.0 {
                "Idle"
            } else {
                "BelowNormal"
            };
            if let Err(e) = SetPriorityClass(process, NORMAL_PRIORITY_CLASS) {
                log::warn!("[PERF] Started at {was} priority and couldn't raise it: {e:?}");
                return;
            }
            let memory = MEMORY_PRIORITY_INFORMATION {
                MemoryPriority: MEMORY_PRIORITY_NORMAL,
            };
            let memory_set = SetProcessInformation(
                process,
                ProcessMemoryPriority,
                &memory as *const _ as *const _,
                std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
            );
            if let Err(e) = memory_set {
                log::warn!("[PERF] Raised from {was} to Normal priority, but not memory priority: {e:?}");
            } else {
                log::info!("[PERF] Started at {was} priority (e.g. by Task Scheduler); raised to Normal");
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub use windows_impl::{
    apply_thread_performance_affinity, get_performance_core_affinity_mask, keep_background_inference_at_speed,
    query_logical_processor_cores, restore_normal_process_priority,
};

#[cfg(not(target_os = "windows"))]
pub fn restore_normal_process_priority() {}

#[cfg(not(target_os = "windows"))]
pub fn keep_background_inference_at_speed() {}

#[cfg(not(target_os = "windows"))]
pub fn get_performance_core_affinity_mask() -> Option<usize> {
    None
}

#[cfg(not(target_os = "windows"))]
pub fn apply_thread_performance_affinity() {
    // Safe no-op on non-Windows platforms (macOS, Linux).
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_homogeneous_cpu_no_restriction() {
        // Simulating AMD Ryzen 8 cores / 16 threads, all EfficiencyClass = 0
        let cores = vec![
            (0, 0x0003),
            (0, 0x000C),
            (0, 0x0030),
            (0, 0x00C0),
            (0, 0x0300),
            (0, 0x0C00),
            (0, 0x3000),
            (0, 0xC000),
        ];
        let mask = compute_hybrid_p_core_mask(&cores);
        assert_eq!(mask, None);

        let topo = compute_topology_from_cores(&cores).unwrap();
        assert!(!topo.is_hybrid);
        assert_eq!(topo.p_core_count, 8);
        assert_eq!(topo.e_core_count, 0);
        assert_eq!(topo.p_core_affinity_mask, None);
    }

    #[test]
    fn test_intel_alder_lake_hybrid_detection() {
        // Simulating Intel i7-12700K: 8 P-cores (hyperthreaded, class 1) + 4 E-cores (single-threaded, class 0)
        let cores = vec![
            // 8 P-cores
            (1, 0x0000_0003),
            (1, 0x0000_000C),
            (1, 0x0000_0030),
            (1, 0x0000_00C0),
            (1, 0x0000_0300),
            (1, 0x0000_0C00),
            (1, 0x0000_3000),
            (1, 0x0000_C000),
            // 4 E-cores
            (0, 0x0001_0000),
            (0, 0x0002_0000),
            (0, 0x0004_0000),
            (0, 0x0008_0000),
        ];

        let mask = compute_hybrid_p_core_mask(&cores);
        assert_eq!(mask, Some(0x0000_FFFF));

        let topo = compute_topology_from_cores(&cores).unwrap();
        assert!(topo.is_hybrid);
        assert_eq!(topo.p_core_count, 8);
        assert_eq!(topo.e_core_count, 4);
        assert_eq!(topo.total_cores, 12);
        assert_eq!(topo.p_core_affinity_mask, Some(0x0000_FFFF));
    }

    #[test]
    fn test_intel_meteor_lake_three_classes() {
        // Simulating 3 efficiency classes: LP-E cores (0), E-cores (1), P-cores (2)
        let cores = vec![
            (0, 0x0001), // LP-E
            (0, 0x0002), // LP-E
            (1, 0x0004), // E
            (1, 0x0008), // E
            (2, 0x0030), // P (HT)
            (2, 0x00C0), // P (HT)
        ];

        let mask = compute_hybrid_p_core_mask(&cores);
        assert_eq!(mask, Some(0x00F0));

        let topo = compute_topology_from_cores(&cores).unwrap();
        assert!(topo.is_hybrid);
        assert_eq!(topo.p_core_count, 2);
        assert_eq!(topo.e_core_count, 4);
        assert_eq!(topo.p_core_affinity_mask, Some(0x00F0));
    }

    #[test]
    fn test_case_a_intel_i9_13900k_hybrid() {
        // Case A: Intel Core i9-13900K (Hybrid)
        // 8 P-cores (16 threads with SMT, EfficiencyClass = 1) + 16 E-cores (16 threads without SMT, EfficiencyClass = 0)
        let mut raw_buffer = Vec::new();
        let mut cores = Vec::new();

        // 8 P-cores (each has 2 threads)
        for i in 0..8 {
            let mask = 0x3 << (i * 2);
            cores.push((1u8, mask));
            raw_buffer.extend_from_slice(&build_synthetic_core_record(1, mask));
        }
        // 16 E-cores (threads 16..31)
        for i in 0..16 {
            let mask = 0x1 << (16 + i);
            cores.push((0u8, mask));
            raw_buffer.extend_from_slice(&build_synthetic_core_record(0, mask));
        }

        // Test algorithmic core
        let mask = compute_hybrid_p_core_mask(&cores);
        assert_eq!(mask, Some(0x0000_FFFF), "P-core mask must isolate threads 0..15");

        let topo = compute_topology_from_cores(&cores).unwrap();
        assert!(topo.is_hybrid);
        assert_eq!(topo.p_core_count, 8);
        assert_eq!(topo.e_core_count, 16);
        assert_eq!(topo.total_cores, 24);

        // Test raw binary buffer parsing (simulating Windows Win32 API return buffer)
        let parsed_cores = parse_processor_info_bytes(&raw_buffer).expect("Parse raw buffer");
        assert_eq!(parsed_cores.len(), 24);
        let parsed_mask = compute_hybrid_p_core_mask(&parsed_cores);
        assert_eq!(parsed_mask, Some(0x0000_FFFF));
    }

    #[test]
    fn test_case_b_intel_core_ultra_7_155h_3tier() {
        // Case B: Intel Core Ultra 7 155H (3-Tier Hybrid)
        // 6 P-cores (eff=2) + 8 E-cores (eff=1) + 2 LP E-cores (eff=0)
        let mut raw_buffer = Vec::new();
        let mut cores = Vec::new();

        // 2 LP E-cores (threads 0..1)
        for i in 0..2 {
            let mask = 1 << i;
            cores.push((0u8, mask));
            raw_buffer.extend_from_slice(&build_synthetic_core_record(0, mask));
        }
        // 8 E-cores (threads 2..9)
        for i in 0..8 {
            let mask = 1 << (2 + i);
            cores.push((1u8, mask));
            raw_buffer.extend_from_slice(&build_synthetic_core_record(1, mask));
        }
        // 6 P-cores with SMT (threads 10..21)
        let mut p_expected_mask = 0usize;
        for i in 0..6 {
            let mask = 0x3 << (10 + i * 2);
            p_expected_mask |= mask;
            cores.push((2u8, mask));
            raw_buffer.extend_from_slice(&build_synthetic_core_record(2, mask));
        }

        let mask = compute_hybrid_p_core_mask(&cores);
        assert_eq!(
            mask,
            Some(p_expected_mask),
            "Must isolate only highest EfficiencyClass (eff=2)"
        );

        let topo = compute_topology_from_cores(&cores).unwrap();
        assert!(topo.is_hybrid);
        assert_eq!(topo.p_core_count, 6);
        assert_eq!(topo.e_core_count, 10); // 8 E + 2 LP-E
        assert_eq!(topo.total_cores, 16);

        // Test raw binary buffer parsing
        let parsed_cores = parse_processor_info_bytes(&raw_buffer).expect("Parse raw buffer");
        assert_eq!(parsed_cores.len(), 16);
        let parsed_mask = compute_hybrid_p_core_mask(&parsed_cores);
        assert_eq!(parsed_mask, Some(p_expected_mask));
    }

    #[test]
    fn test_case_c_amd_ryzen_9_7950x_homogeneous() {
        // Case C: AMD Ryzen 9 7950X (Homogeneous)
        // 16 cores / 32 threads, all EfficiencyClass = 0
        let mut raw_buffer = Vec::new();
        let mut cores = Vec::new();

        for i in 0..16 {
            let mask = 0x3 << (i * 2);
            cores.push((0u8, mask));
            raw_buffer.extend_from_slice(&build_synthetic_core_record(0, mask));
        }

        let mask = compute_hybrid_p_core_mask(&cores);
        assert_eq!(mask, None, "Homogeneous CPU must return None to avoid core starvation");

        let topo = compute_topology_from_cores(&cores).unwrap();
        assert!(!topo.is_hybrid);
        assert_eq!(topo.p_core_count, 16);
        assert_eq!(topo.e_core_count, 0);
        assert_eq!(topo.p_core_affinity_mask, None);

        // Test raw binary buffer parsing
        let parsed_cores = parse_processor_info_bytes(&raw_buffer).expect("Parse raw buffer");
        assert_eq!(parsed_cores.len(), 16);
        let parsed_mask = compute_hybrid_p_core_mask(&parsed_cores);
        assert_eq!(parsed_mask, None);
    }

    #[test]
    fn test_empty_cores_slice() {
        assert_eq!(compute_hybrid_p_core_mask(&[]), None);
        assert_eq!(compute_topology_from_cores(&[]), None);
        assert_eq!(parse_processor_info_bytes(&[]), None);
        assert_eq!(parse_processor_info_bytes(&[0u8; 10]), None);
    }

    #[test]
    fn test_non_windows_degradation() {
        #[cfg(not(target_os = "windows"))]
        {
            assert_eq!(get_performance_core_affinity_mask(), None);
            apply_thread_performance_affinity();
        }
    }
}

#[cfg(all(test, target_os = "windows"))]
mod windows_tests {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetPriorityClass, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    };

    #[test]
    fn a_process_started_low_comes_back_to_normal_and_workers_run_unthrottled() {
        unsafe {
            SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS).unwrap();
        }
        super::restore_normal_process_priority();
        assert_eq!(
            unsafe { GetPriorityClass(GetCurrentProcess()) },
            NORMAL_PRIORITY_CLASS.0
        );
        // Must not fail or panic on a background thread.
        std::thread::spawn(super::keep_background_inference_at_speed)
            .join()
            .unwrap();
    }
}
