//! Prints what this reader finds in a file, to be compared with another one:
//! `native/scripts/compare-matroska.py FILE...` does that with `ffprobe`.
//!
//! `packets FILE [SEEK_MS...]` prints one line for each packet of the video track:
//! time in nanoseconds, 1 for a keyframe, and size. For each time to seek to, it
//! prints the packet that the reader continues with instead.

use std::{fs::File, io, process::ExitCode};

use visual_manager_matroska::{Error, Input, Matroska, Packet};

struct Disk(File, u64);

impl Input for Disk {
    fn len(&self) -> u64 {
        self.1
    }

    #[cfg(unix)]
    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        std::os::unix::fs::FileExt::read_at(&self.0, buffer, offset)
    }

    #[cfg(not(unix))]
    fn read_at(&self, _: &mut [u8], _: u64) -> io::Result<usize> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let file = args.next().expect("a file");
    let times: Vec<i64> = args
        .map(|time| {
            time.to_str()
                .and_then(|time| time.parse().ok())
                .expect("ms")
        })
        .collect();
    let file = File::open(file).expect("readable");
    let size = file.metadata().expect("metadata").len();
    match read(Disk(file, size), &times) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            println!("{error:?}");
            ExitCode::FAILURE
        }
    }
}

fn read(input: Disk, times: &[i64]) -> Result<(), Error> {
    let go_on = &|| false;
    let mut reader = Matroska::open(input, go_on)?;
    let print = |packet: &Packet| {
        let key = u8::from(packet.key);
        println!("{},{key},{}", packet.pts_ns, packet.data.len());
    };
    for ms in times {
        reader.seek(ms * 1_000_000, go_on)?;
        match reader.next_packet(go_on)? {
            Some(packet) => print(&packet),
            None => println!("end"),
        }
    }
    while times.is_empty()
        && let Some(packet) = reader.next_packet(go_on)?
    {
        print(&packet);
    }
    eprintln!("{} bytes read", reader.read_bytes());
    Ok(())
}
