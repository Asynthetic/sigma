//! Prints what the probe and one poster of a single file cost, without naming the
//! file. Run it once per file, so that the peak belongs to it:
//!
//! `measure <file> [longest side]`
//!
//! `cached` is how much of the file came into the page cache during the call,
//! whichever process read it. It is only meaningful for a file that was not
//! cached before.
#![expect(deprecated, reason = "libc is enough for one conversion factor")]

use std::{
    fs::File, mem, os::fd::AsRawFd, path::Path, ptr, sync::atomic::AtomicBool, time::Instant,
};

use visual_manager_video as video;

fn main() {
    let mut arguments = std::env::args_os().skip(1);
    let path = arguments.next().expect("a file");
    let path = Path::new(&path);
    let side = arguments
        .next()
        .map_or(256, |side| side.to_str().unwrap().parse().unwrap());
    let cancelled = AtomicBool::new(false);
    let size = path.metadata().expect("a readable file").len();

    let cached = resident(path);
    let start = Instant::now();
    let probe = video::probe(path, &cancelled);
    let probing = start.elapsed();
    let probed = resident(path);
    let Ok(probe) = probe else {
        println!("probe failed: {:?}", probe.unwrap_err());
        return;
    };
    let before = usage();
    let start = Instant::now();
    let poster = video::poster(path, side, &cancelled);
    let making = start.elapsed();
    let after = usage();
    let color = probe.color;
    print!(
        "{:?} {:?} {}x{} (coded {}x{}, turned {}) {:?}/{:?}/{:?}{} {:.3} s {:.3} fps, {:.1} MB | \
         probe {:.1} ms, cached {} KiB (before {} KiB) | ",
        probe.container,
        probe.codec,
        probe.width,
        probe.height,
        probe.coded_width,
        probe.coded_height,
        probe.rotation,
        color.primaries,
        color.transfer,
        color.matrix,
        if color.full_range { " full" } else { "" },
        probe
            .duration
            .map_or(0.0, |duration| duration.as_secs_f64()),
        probe.frame_rate.unwrap_or(0.0),
        size as f64 / 1e6,
        probing.as_secs_f64() * 1e3,
        (probed - cached) / 1024,
        cached / 1024,
    );
    match poster {
        Ok(poster) => {
            let count = (poster.bgra.len() / 4) as f64;
            let mean = |channel| {
                let sum: u64 = poster
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|pixel| u64::from(pixel[channel]))
                    .sum();
                sum as f64 / count
            };
            println!(
                "poster {}x{} {:.1} ms, cpu {:.1} ms, cached {} KiB, disk {} KiB, peak {:.1} MB, \
                 estimate {:.1} MB, mean rgb {:.0} {:.0} {:.0}",
                poster.width,
                poster.height,
                making.as_secs_f64() * 1e3,
                (after.cpu_ns - before.cpu_ns) as f64 / 1e6,
                (resident(path) - probed) / 1024,
                (after.disk - before.disk) / 1024,
                after.peak as f64 / 1e6,
                video::working_bytes(&probe, side) as f64 / 1e6,
                mean(2),
                mean(1),
                mean(0),
            );
        }
        Err(error) => println!("poster failed: {error:?}"),
    }
}

struct Usage {
    cpu_ns: u64,
    disk: u64,
    peak: u64,
}

fn usage() -> Usage {
    let mut info: libc::rusage_info_v4 = unsafe { mem::zeroed() };
    // SAFETY: the buffer has the layout of the requested version.
    let status = unsafe {
        libc::proc_pid_rusage(
            std::process::id() as i32,
            libc::RUSAGE_INFO_V4,
            (&raw mut info).cast(),
        )
    };
    assert_eq!(status, 0);
    let mut base = libc::mach_timebase_info { numer: 0, denom: 0 };
    // SAFETY: the output is writable.
    unsafe { libc::mach_timebase_info(&mut base) };
    Usage {
        cpu_ns: (info.ri_user_time + info.ri_system_time) * u64::from(base.numer)
            / u64::from(base.denom),
        disk: info.ri_diskio_bytesread,
        peak: info.ri_lifetime_max_phys_footprint,
    }
}

/// Bytes of the file in the page cache. Mapping it does not read it.
fn resident(path: &Path) -> u64 {
    let file = File::open(path).expect("a readable file");
    let size = file.metadata().unwrap().len() as usize;
    // SAFETY: the mapping is never read, only asked about, and removed again.
    unsafe {
        let page = libc::sysconf(libc::_SC_PAGESIZE) as usize;
        let map = libc::mmap(
            ptr::null_mut(),
            size,
            libc::PROT_READ,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        );
        assert_ne!(map, libc::MAP_FAILED);
        let mut pages = vec![0_i8; size.div_ceil(page)];
        assert_eq!(libc::mincore(map, size, pages.as_mut_ptr()), 0);
        libc::munmap(map, size);
        pages.iter().filter(|state| **state & 1 != 0).count() as u64 * page as u64
    }
}
