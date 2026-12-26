//! Several turns of one file have previews of their own, which must agree about the
//! revision of the file. Written by an independent reviewer, who found that they did
//! not.

use std::{sync::atomic::Ordering, time::Duration};

use visual_manager_core::{
    geometry::Turn,
    identity::{AssetId, Catalog, Fingerprint, Locator, Observation, Reconciled},
    previews::{Demand, Failure, Job, Limits, Outcome, Previews, Shown, Source, Work},
};
const MIB: u64 = 1 << 20;

const LIMITS: Limits = Limits {
    held_bytes: 256 * MIB,
    working_bytes: 256 * MIB,
    jobs: 6,
    threads: 12,
    upload_bytes: 8 * MIB,
    parked_bytes: 48 * MIB,
    patience: Duration::from_secs(3),
};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Img {
    rev: u64,
    turn: Turn,
    side: u32,
}

fn assets(n: usize) -> Vec<AssetId> {
    let mut c = Catalog::default();
    (0..n)
        .map(|i| {
            match c.observe(Observation {
                locator: Locator::new(format!("/{i}").into()),
                file_key: None,
                revision: None,
            }) {
                Reconciled::New { id, .. } => id,
                _ => panic!(),
            }
        })
        .collect()
}

fn fp(rev: u64) -> Fingerprint {
    Fingerprint {
        volume: 1,
        file: 1,
        size: 1,
        modified_ns: rev.into(),
        changed_ns: 0,
    }
}

fn source(rev: u64) -> Source {
    let (width, height) = if rev % 2 == 1 {
        (3000, 2000)
    } else {
        (2000, 3000)
    };
    Source {
        width,
        height,
        fingerprint: fp(rev),
        decode_mib: [1, 1, 1, 1, 1, 2, 8, 32, 96],
    }
}

fn size(side: u32) -> u64 {
    u64::from(side) * u64::from((side * 2).div_ceil(3)) * 4
}

fn d(asset: Shown, pixels: f64) -> Demand<Shown> {
    Demand {
        asset,
        pixels,
        distance: 0.,
        selected: false,
        visible: true,
    }
}

fn read(job: &Job<Shown>, rev: u64) -> Outcome<Img> {
    match job.work {
        Work::Probe if job.source.is_some_and(|s| s.fingerprint == fp(rev)) => Outcome::Unchanged,
        Work::Probe => Outcome::Probed(source(rev)),
        Work::Load(side) | Work::Decode(side) => Outcome::Decoded {
            fingerprint: fp(rev),
            bytes: size(side),
            preview: Img {
                rev,
                turn: job.asset.turn,
                side,
            },
        },
    }
}

/// What `WorkspaceView::demand_previews` does.
fn frame(p: &mut Previews<Img, Shown>, wanted: &[Demand<Shown>]) {
    let new: Vec<_> = wanted
        .iter()
        .map(|d| d.asset)
        .filter(|&s| !p.knows(s))
        .collect();
    let share = MIB / new.len().max(1) as u64;
    for s in new {
        for o in s.others() {
            p.adopt(s, o, share, |i| Img { turn: s.turn, ..*i });
        }
    }
    p.want(wanted.iter().copied());
}

fn work(p: &mut Previews<Img, Shown>, rev: u64) {
    while let Some(j) = p.dispatch() {
        p.complete(j.id, read(&j, rev));
        told(p, j.asset);
    }
}

/// What `WorkspaceView::finish_preview` does.
fn told(p: &mut Previews<Img, Shown>, s: Shown) {
    if let Some(f) = p.source(s).map(|s| s.fingerprint) {
        for o in s.others() {
            p.outdate(o, f);
        }
    }
}

#[test]

fn turning_back_after_the_file_changed_does_not_show_the_old_file() {
    let a = assets(1)[0];
    let none = Shown {
        asset: a,
        turn: Turn::None,
    };
    let right = Shown {
        asset: a,
        turn: Turn::Right,
    };
    let mut p = Previews::new(LIMITS);
    frame(&mut p, &[d(none, 100.)]);
    work(&mut p, 1);
    frame(&mut p, &[d(right, 100.)]);
    work(&mut p, 1);
    p.recheck();
    frame(&mut p, &[d(right, 100.)]);
    work(&mut p, 2);
    assert_eq!(p.paint(right, 100.).unwrap().rev, 2);
    // The user turns it back. The current file is known and in memory.
    frame(&mut p, &[d(none, 100.)]);
    assert_eq!(
        p.source(none).unwrap().fingerprint,
        fp(2),
        "source is that of the old file"
    );
}

#[test]

fn turning_back_paint() {
    let a = assets(1)[0];
    let none = Shown {
        asset: a,
        turn: Turn::None,
    };
    let right = Shown {
        asset: a,
        turn: Turn::Right,
    };
    let mut p = Previews::new(LIMITS);
    frame(&mut p, &[d(none, 100.)]);
    work(&mut p, 1);
    frame(&mut p, &[d(right, 100.)]);
    work(&mut p, 1);
    p.recheck();
    frame(&mut p, &[d(right, 100.)]);
    work(&mut p, 2);
    frame(&mut p, &[d(none, 100.)]);
    assert_eq!(p.paint(none, 100.).unwrap().rev, 2, "paints the old file");
}

#[test]

fn both_turns_on_screen_agree_once_settled() {
    let a = assets(1)[0];
    let none = Shown {
        asset: a,
        turn: Turn::None,
    };
    let right = Shown {
        asset: a,
        turn: Turn::Right,
    };
    let mut p = Previews::new(LIMITS);
    let both = [d(none, 100.), d(right, 100.)];
    frame(&mut p, &both);
    work(&mut p, 1);
    // The file changes while the window stays active; the right one is enlarged.
    for _ in 0..5 {
        frame(&mut p, &[d(none, 100.), d(right, 500.)]);
        work(&mut p, 2);
    }
    assert!(p.is_settled());
    let (n, r) = (
        *p.paint(none, 100.).unwrap(),
        *p.paint(right, 500.).unwrap(),
    );
    assert_eq!((n.rev, r.rev), (2, 2));
}
/// None is evicted by browsing, Right stays on screen.
fn browsed() -> (Previews<Img, Shown>, impl Fn(Turn) -> Shown) {
    let ids = assets(40);
    let a = ids[0];
    let s = move |turn| Shown { asset: a, turn };
    let mut p = Previews::new(Limits {
        held_bytes: 100_000,
        ..LIMITS
    });
    frame(&mut p, &[d(s(Turn::None), 30.)]);
    work(&mut p, 1);
    for &b in &ids[1..] {
        frame(
            &mut p,
            &[
                d(s(Turn::Right), 30.),
                d(
                    Shown {
                        asset: b,
                        turn: Turn::None,
                    },
                    30.,
                ),
            ],
        );
        work(&mut p, 1);
    }
    assert!(p.tiers(s(Turn::None)).0.is_empty() && p.tiers(s(Turn::Right)).0 == [32]);
    (p, s)
}

#[test]

fn adopting_finds_the_turn_that_has_a_picture() {
    let (mut p, s) = browsed();
    frame(&mut p, &[d(s(Turn::Half), 30.)]);
    assert!(
        p.paint(s(Turn::Half), 30.).is_some(),
        "blank although Right had a small picture"
    );
}

#[test]

fn turning_back_to_an_evicted_turn_is_not_blank() {
    let (mut p, s) = browsed();
    frame(&mut p, &[d(s(Turn::None), 30.)]);
    assert!(
        p.paint(s(Turn::None), 30.).is_some(),
        "blank although Right had a small picture"
    );
}

#[test]

fn random_turns_respect_limits_and_settle() {
    for seed in 0..200u64 {
        let mut st = seed.wrapping_add(99);
        let mut rnd = |n: u64| {
            st = st
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (st >> 33) % n
        };
        let ids = assets(20);
        let lim = Limits {
            held_bytes: 6 * MIB,
            working_bytes: 64 * MIB,
            jobs: 3,
            threads: 5,
            patience: Duration::from_secs(600),
            ..LIMITS
        };
        let mut p = Previews::new(lim);
        let mut running: Vec<(Job<Shown>, u64)> = vec![];
        let mut rev = 1u64;
        let mut demands: Vec<Demand<Shown>> = vec![];
        for _ in 0..600 {
            match rnd(10) {
                0..3 => {
                    let px = (20u64 << rnd(6)) as f64;
                    demands = (0..rnd(25))
                        .map(|_| Demand {
                            distance: rnd(1000) as f64,
                            visible: rnd(4) != 0,
                            ..d(
                                Shown {
                                    asset: ids[rnd(20) as usize],
                                    turn: Turn::ALL[rnd(4) as usize],
                                },
                                px,
                            )
                        })
                        .collect();
                    frame(&mut p, &demands);
                }
                3..6 => {
                    for j in p.dispatch_batch() {
                        running.push((j, rev));
                    }
                }
                6..9 if !running.is_empty() => {
                    let (j, r) = running.swap_remove(rnd(running.len() as u64) as usize);
                    let near = j.asset.others().find_map(|o| p.held(o, &j).map(|i| i.rev));
                    if let Some(n) = near {
                        assert_eq!(fp(n), j.source.unwrap().fingerprint);
                    }
                    let o = if j.cancelled.load(Ordering::Relaxed) && rnd(2) == 0 {
                        Outcome::Cancelled
                    } else {
                        read(&j, r)
                    };
                    p.complete(j.id, o);
                    told(&mut p, j.asset);
                }
                9 if rnd(10) == 0 => {
                    rev += 1;
                    p.recheck();
                }
                _ => {
                    for d in &demands {
                        if let Some(i) = p.paint(d.asset, d.pixels) {
                            assert_eq!(i.turn, d.asset.turn);
                        }
                    }
                }
            }
            let s = p.stats();
            assert!(s.held_bytes <= lim.held_bytes);
            assert!(s.running == 1 || s.working_bytes <= lim.working_bytes);
        }
        p.recheck();
        for (j, r) in running.drain(..) {
            p.complete(j.id, read(&j, r));
            told(&mut p, j.asset);
        }
        for _ in 0..5 {
            frame(&mut p, &demands);
            work(&mut p, rev);
        }
        frame(&mut p, &demands);
        assert!(p.is_settled());
        for d in demands.iter().filter(|d| d.visible) {
            if p.tiers(d.asset).1.is_some() {
                let i = loop {
                    if let Some(i) = p.paint(d.asset, d.pixels) {
                        break *i;
                    }
                    frame(&mut p, &demands);
                };
                assert_eq!((i.rev, i.turn), (rev, d.asset.turn));
            }
        }
    }
}

/// Another reviewer found that this went on forever.
#[test]
fn a_file_that_went_away_is_not_read_again_for_every_turn() {
    let a = assets(1)[0];
    let [none, right] = [Turn::None, Turn::Right].map(|turn| Shown { asset: a, turn });
    for recheck in [false, true] {
        let mut p = Previews::new(LIMITS);
        frame(&mut p, &[d(none, 1000.)]);
        work(&mut p, 1);
        if recheck {
            frame(&mut p, &[d(right, 1000.)]);
            work(&mut p, 1);
            p.recheck();
        }
        let mut jobs = 0;
        for _ in 0..100 {
            frame(&mut p, &[d(right, 1000.)]);
            while let Some(job) = p.dispatch() {
                jobs += 1;
                p.complete(job.id, Outcome::Failed(Failure::Unavailable));
                told(&mut p, right);
            }
        }
        assert!(jobs < 10, "{jobs}");
        assert_eq!(p.failure(right), Some(Failure::Unavailable));
        // It is back.
        p.recheck();
        for _ in 0..3 {
            frame(&mut p, &[d(right, 1000.)]);
            work(&mut p, 2);
        }
        assert_eq!(p.paint(right, 1000.).unwrap().rev, 2);
    }
}
