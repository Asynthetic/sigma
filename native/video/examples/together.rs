//! Makes posters of many files in one process and prints how long that took and
//! what it needed, without naming the files:
//!
//! `together <threads> <longest side> <file>...`
//!
//! The first poster of a process is left out of the times, since it also starts
//! the decoder.

use std::{
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};

use visual_manager_video as video;

fn main() {
    let mut arguments = std::env::args_os().skip(1);
    let mut number = || arguments.next()?.to_str()?.parse::<u32>().ok();
    let (threads, side) = number().zip(number()).expect("two numbers");
    let files: Vec<PathBuf> = arguments.map(PathBuf::from).collect();
    let cancelled = AtomicBool::new(false);
    let _ = video::poster(&files[0], side, &cancelled);

    let next = AtomicUsize::new(0);
    let times = Mutex::new(Vec::new());
    let start = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let start = Instant::now();
                    video::poster(file, side, &cancelled).expect("a poster");
                    let time = start.elapsed().as_secs_f64() * 1e3;
                    times.lock().unwrap().push(time);
                }
            });
        }
    });
    let elapsed = start.elapsed().as_secs_f64();
    let mut times = times.into_inner().unwrap();
    times.sort_by(f64::total_cmp);
    let at = |percent: usize| times[(times.len() * percent).div_ceil(100).max(1) - 1];
    println!(
        "{threads} threads, {side} pixels: {} posters in {elapsed:.2} s, each p50 {:.1} p95 {:.1} \
         max {:.1} ms, peak {} MB",
        times.len(),
        at(50),
        at(95),
        at(100),
        peak() / 1_000_000
    );
}

fn peak() -> u64 {
    // SAFETY: the buffer has the layout of the requested version, and zeros are
    // valid for it.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let process = std::process::id() as i32;
        libc::proc_pid_rusage(process, libc::RUSAGE_INFO_V4, (&raw mut info).cast());
        info.ri_lifetime_max_phys_footprint
    }
}
