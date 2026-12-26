//! What a run costs, as the kernel counts it.

use std::{mem, time::Duration};

#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    pub cpu: Duration,
    pub footprint: u64,
    pub peak: u64,
}

/// Of this process, or of another one of the same user.
#[expect(deprecated, reason = "libc is enough for one conversion factor")]
pub fn usage(process: i32) -> Option<Usage> {
    // SAFETY: the buffer has the layout of the requested version, and zeros are
    // valid for it.
    let mut info: libc::rusage_info_v4 = unsafe { mem::zeroed() };
    // SAFETY: as above.
    let status =
        unsafe { libc::proc_pid_rusage(process, libc::RUSAGE_INFO_V4, (&raw mut info).cast()) };
    let mut base = libc::mach_timebase_info { numer: 0, denom: 0 };
    // SAFETY: the output is writable.
    unsafe { libc::mach_timebase_info(&mut base) };
    let ticks = info.ri_user_time + info.ri_system_time;
    (status == 0).then(|| Usage {
        cpu: Duration::from_nanos(ticks * u64::from(base.numer) / u64::from(base.denom.max(1))),
        footprint: info.ri_phys_footprint,
        peak: info.ri_lifetime_max_phys_footprint,
    })
}

pub fn own() -> Usage {
    usage(std::process::id() as i32).unwrap_or_default()
}

/// Processor time of the calling thread.
pub fn thread_time() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the output is writable.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// The processes in which macOS decodes video, for all apps of the user.
pub fn decoders() -> Vec<(i32, Usage)> {
    let mut processes = vec![0_i32; 8192];
    let bytes = mem::size_of_val(&processes[..]) as i32;
    // SAFETY: the buffer has the size that is passed.
    let count = unsafe { libc::proc_listallpids(processes.as_mut_ptr().cast(), bytes) };
    processes.truncate(count.max(0) as usize);
    processes
        .into_iter()
        .filter(|process| {
            let mut name = [0_u8; 128];
            // SAFETY: as above.
            let length =
                unsafe { libc::proc_name(*process, name.as_mut_ptr().cast(), name.len() as u32) };
            name[..length.max(0) as usize].starts_with(b"VTDecoderXPC")
        })
        .filter_map(|process| Some((process, usage(process)?)))
        .collect()
}

/// Middle, 95th and 99th percentile and maximum in milliseconds.
pub fn spread(samples: &mut [f64]) -> String {
    samples.sort_by(f64::total_cmp);
    let at = |percent: usize| {
        let index = (samples.len() * percent).div_ceil(100).max(1) - 1;
        samples.get(index).copied().unwrap_or(f64::NAN)
    };
    format!(
        "p50 {:.1} p95 {:.1} p99 {:.1} max {:.1} ms (n={})",
        at(50),
        at(95),
        at(99),
        at(100),
        samples.len()
    )
}

pub fn milliseconds(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}
