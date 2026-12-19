//! Replays real PHD2 guide logs through tomoshibi's guide algorithms.
//!
//! The logs come from PHD2's own test data; see
//! `LICENSES/PHD2-MPI-IS-GP.txt`. Each step's logged error goes into the
//! algorithm built from the log header's settings, and the result is
//! compared with the correction PHD2 logged. The log rounds to three
//! places, so a match is a difference of at most 0.0015 px.

use tomoshibi::guide_log::{Axis, GuideLog, ReplayPoint, replay};

const TOLERANCE: f64 = 0.0015;

fn load(name: &str) -> GuideLog {
    let path = format!("{}/tests/data/phd2/{name}", env!("CARGO_MANIFEST_DIR"));
    GuideLog::parse(&std::fs::read_to_string(path).unwrap())
}

fn mismatches(points: &[ReplayPoint]) -> Vec<ReplayPoint> {
    points
        .iter()
        .filter(|p| p.difference().abs() > TOLERANCE)
        .copied()
        .collect()
}

#[test]
fn every_step_matches_on_a_hysteresis_and_resist_switch_log() {
    let log = load("performance_dataset07.txt");
    assert_eq!(log.sessions.len(), 1);
    for axis in [Axis::Ra, Axis::Dec] {
        let points = replay(&log.sessions[0], axis).unwrap();
        assert_eq!(points.len(), 372);
        assert_eq!(mismatches(&points), vec![], "{axis:?}");
    }
}

#[test]
fn steps_match_except_where_the_log_rounds_onto_the_minimum_move() {
    let log = load("performance_dataset03.txt");
    let session = &log.sessions[0];

    // RA: Hysteresis, minimum move 0.100. Frame 359's error is logged as
    // 0.100: PHD2 saw just under the minimum move and made no correction,
    // and the next frame carries the difference in history.
    let ra = mismatches(&replay(session, Axis::Ra).unwrap());
    assert_eq!(ra.iter().map(|p| p.frame).collect::<Vec<_>>(), [359, 360]);
    assert_eq!(ra[0].raw, 0.1);
    assert_eq!(ra[0].logged, 0.0);

    // Dec: ResistSwitch, minimum move 0.100; the same at frame 58.
    let dec = mismatches(&replay(session, Axis::Dec).unwrap());
    assert_eq!(dec.iter().map(|p| p.frame).collect::<Vec<_>>(), [58]);
    assert_eq!(dec[0].raw, -0.1);
    assert_eq!(dec[0].logged, 0.0);
}
