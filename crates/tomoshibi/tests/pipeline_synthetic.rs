//! The frame pipeline on synthetic frames: a sensor with dark current,
//! hot and cold pixels, cleaned by a dark library or a defect map before
//! guiding; software binning; and automatic exposure.

mod common;
use common::*;

use tomoshibi::darks::{DarkFrame, DefectMap, DefectMapBuilder};
use tomoshibi::exposure::AutoExposure;
use tomoshibi::image::NoiseReduction;
use tomoshibi::pipeline::{Correction, PipelineSettings};
use tomoshibi::star::{self, DEFAULT_MAX_HFD, DEFAULT_MIN_HFD, FindMode};

/// The guide star starts at (120, 120). These hot pixels sit inside the
/// 15-pixel search region around it, brighter than the star's peak.
const NEAR_HOT: [(usize, usize, i32); 3] =
    [(126, 114, 30_000), (113, 125, 12_000), (128, 128, 6_000)];

/// A sensor's fixed pattern: a dark-current glow from one corner, hot
/// pixels near the guide star and scattered over the frame, and a few
/// cold pixels.
fn sensor_pattern(seed: u64) -> (Vec<i32>, Vec<(usize, usize)>) {
    let mut rng = Rng::new(seed);
    let mut p = vec![0i32; W * H];
    for y in 0..H {
        for x in 0..W {
            // amp glow: 300 ADU at the corner, fading over 80 px
            let d = ((x * x + y * y) as f64).sqrt();
            p[y * W + x] = (300.0 * (-d / 80.0).exp()) as i32;
        }
    }
    let mut defects = Vec::new();
    for &(x, y, v) in &NEAR_HOT {
        p[y * W + x] += v;
        defects.push((x, y));
    }
    for _ in 0..60 {
        let x = (rng.uniform() * W as f64) as usize;
        let y = (rng.uniform() * H as f64) as usize;
        if (x as i32 - 120).abs() < 25 && (y as i32 - 120).abs() < 25 {
            continue;
        }
        p[y * W + x] += 2000 + (rng.uniform() * 20_000.0) as i32;
        defects.push((x, y));
    }
    for _ in 0..10 {
        let x = (rng.uniform() * W as f64) as usize;
        let y = (rng.uniform() * H as f64) as usize;
        p[y * W + x] -= 700;
        defects.push((x, y));
    }
    (p, defects)
}

/// A master dark: the mean of `n` frames with the shutter closed.
fn master_dark(pattern: &[i32], n: u64, exposure_ms: u32) -> DarkFrame {
    let frames: Vec<GuideFrame> = (0..n)
        .map(|i| {
            let mut data = Scene::new(W, H, 800.0)
                .with_noise(8.0, 1.0)
                .render(1000 + i);
            add_pattern(&mut data, pattern);
            GuideFrame::new(W, H, data).unwrap()
        })
        .collect();
    DarkFrame::average(&frames, exposure_ms).unwrap()
}

fn rig_with(pattern: Option<Vec<i32>>, pipeline: Option<FramePipeline>, seed: u64) -> Rig {
    let mut rig = Rig::new(
        wobbly_mount(),
        GuiderSettings::default(),
        GuideMountSettings::default(),
        seed,
    );
    rig.sensor_pattern = pattern;
    rig.pipeline = pipeline;
    rig
}

/// Selects the star, calibrates and guides; the worst distance of the
/// mount's true pointing from where it started guiding, in pixels.
fn guide(rig: &mut Rig, frames: usize) -> f64 {
    try_guide(rig, frames).unwrap()
}

/// The same, or what went wrong.
fn try_guide(rig: &mut Rig, frames: usize) -> Result<f64, String> {
    let frame = rig.frame();
    rig.guider
        .auto_select(&frame, None, &rig.guide_mount)
        .map_err(|e| format!("no star: {e:?}"))?;
    rig.guider
        .start_guiding(CalibrationSettings::default(), &rig.guide_mount)
        .map_err(|e| format!("{e:?}"))?;
    for _ in 0..300 {
        let r = rig.step();
        if rig.guider.is_guiding() {
            break;
        }
        if let Some(e) = r
            .events
            .iter()
            .find(|e| matches!(e, GuiderEvent::CalibrationFailed(_)))
        {
            return Err(format!("{e:?}"));
        }
    }
    if !rig.guider.is_guiding() {
        return Err("guiding never started".into());
    }
    let start = rig.mount.true_offset();
    let worst = (0..frames)
        .map(|_| {
            rig.step();
            let p = rig.mount.true_offset();
            (p.0 - start.0).hypot(p.1 - start.1)
        })
        .fold(0.0, f64::max);
    Ok(worst)
}

fn with_darks(dark: &DarkFrame) -> FramePipeline {
    let mut p = FramePipeline::default();
    p.darks.add(dark.clone());
    p
}

#[test]
fn hot_pixels_by_the_star_spoil_guiding_without_correction() {
    let (pattern, _) = sensor_pattern(11);
    // the 30,000 ADU hot pixel outshines the star's peak, so the star
    // finder sticks to it: the "star" stays put while the mount moves
    for seed in 1..=3 {
        let mut raw = rig_with(Some(pattern.clone()), None, seed);
        let r = try_guide(&mut raw, 60);
        assert!(r.is_err(), "seed {seed}: {r:?}");
    }
}

#[test]
fn a_dark_library_cleans_the_frames_for_guiding() {
    let (pattern, _) = sensor_pattern(11);
    let dark = master_dark(&pattern, 10, EXPOSURE_MS);
    assert_eq!(dark.stack_count, 10);
    for seed in 1..=3 {
        let clean = guide(&mut rig_with(None, None, seed), 120);
        let darked = guide(
            &mut rig_with(Some(pattern.clone()), Some(with_darks(&dark)), seed),
            120,
        );
        // as good as a sensor without the pattern
        assert!(
            (darked - clean).abs() < 0.15,
            "seed {seed}: {clean:.2} {darked:.2}"
        );
    }
    // the processed frame keeps the dark's median as its background and
    // pedestal, and the hot pixels are gone
    let mut data = Scene::new(W, H, 800.0).with_noise(8.0, 1.0).render(5);
    add_pattern(&mut data, &pattern);
    let out = with_darks(&dark).process(GuideFrame::new(W, H, data).unwrap(), EXPOSURE_MS, None);
    assert_eq!(
        out.correction,
        Correction::Dark {
            exposure_ms: EXPOSURE_MS
        }
    );
    assert_eq!(out.frame.pedestal, dark.median());
    assert!(
        out.stats.median.abs_diff(dark.median()) < 5,
        "{:?}",
        out.stats
    );
    assert!(out.stats.max < 1100, "{:?}", out.stats);
}

#[test]
fn a_defect_map_built_from_the_dark_finds_every_defect() {
    let (pattern, defects) = sensor_pattern(11);
    let dark = master_dark(&pattern, 10, EXPOSURE_MS);
    let builder = DefectMapBuilder::new(&dark);
    let map = builder.build();
    // every planted hot and cold pixel, and nothing from the noise or the
    // glow
    assert_eq!(map.len(), defects.len());
    assert!(
        defects
            .iter()
            .all(|&(x, y)| map.contains(x as i32, y as i32))
    );
    // the file round trip
    let text = map.to_text(&builder.map_info("2026-12-19 01:00:00", "Synthetic"));
    assert_eq!(DefectMap::parse(&text), map);

    let mut p = FramePipeline {
        defect_map: Some(map),
        ..FramePipeline::default()
    };
    // the defect map wins over darks, and the glow it leaves is mild
    p.darks.add(dark.clone());
    for seed in 1..=3 {
        let clean = guide(&mut rig_with(None, None, seed), 120);
        let mapped = guide(
            &mut rig_with(Some(pattern.clone()), Some(p.clone()), seed),
            120,
        );
        assert!(
            (mapped - clean).abs() < 0.15,
            "seed {seed}: {clean:.2} {mapped:.2}"
        );
    }
}

#[test]
fn a_3x3_median_alone_gets_past_isolated_hot_pixels() {
    let (pattern, _) = sensor_pattern(11);
    let median = FramePipeline::new(PipelineSettings {
        noise_reduction: NoiseReduction::Median3x3,
        ..PipelineSettings::default()
    });
    for seed in 1..=3 {
        let clean = guide(&mut rig_with(None, None, seed), 120);
        let filtered = guide(
            &mut rig_with(Some(pattern.clone()), Some(median.clone()), seed),
            120,
        );
        assert!(
            (filtered - clean).abs() < 0.3,
            "seed {seed}: {clean:.2} {filtered:.2}"
        );
    }
    // the 2x2 mean only spreads them: a quarter of 30,000 still outshines
    // the star
    let mean = FramePipeline::new(PipelineSettings {
        noise_reduction: NoiseReduction::Mean2x2,
        ..PipelineSettings::default()
    });
    let r = try_guide(&mut rig_with(Some(pattern), Some(mean), 1), 60);
    assert!(r.is_err(), "{r:?}");
}

#[test]
fn software_binning_halves_the_frame_and_guiding_follows() {
    let binned = FramePipeline::new(PipelineSettings {
        software_binning: 2,
        ..PipelineSettings::default()
    });
    // a star at (120.6, 81.2) lands at ((x - 0.5) / 2, (y - 0.5) / 2)
    let data = Scene::new(W, H, 800.0)
        .with_noise(8.0, 1.0)
        .with_star(StarSpec {
            x: 120.6,
            y: 81.2,
            flux: 40_000.0,
            sigma: 1.6,
        })
        .render(3);
    let f = binned
        .process(GuideFrame::new(W, H, data).unwrap(), EXPOSURE_MS, None)
        .frame;
    assert_eq!((f.width(), f.height()), (W / 2, H / 2));
    let s = star::find(
        &f,
        15,
        60,
        40,
        FindMode::Centroid,
        DEFAULT_MIN_HFD,
        DEFAULT_MAX_HFD,
        0,
    );
    assert!(s.was_found());
    assert!(
        (s.x - 60.05).abs() < 0.05 && (s.y - 40.35).abs() < 0.05,
        "{s:?}"
    );
    let mut rig = rig_with(None, Some(binned), 4);
    // guiding in binned pixels keeps the mount near where it started,
    // in full pixels
    let worst = guide(&mut rig, 120);
    let clean = guide(&mut rig_with(None, None, 4), 120);
    assert!(worst < clean + 1.0, "{clean:.2} {worst:.2}");
}

/// A star whose signal grows with the exposure, on a background that
/// does too.
fn exposed(ms: u32, seed: u64) -> GuideFrame {
    let t = f64::from(ms) / 1000.0;
    let data = Scene::new(64, 64, 300.0 + 40.0 * t)
        .with_noise(10.0, 1.0)
        .with_star(StarSpec {
            x: 32.3,
            y: 31.6,
            flux: 4000.0 * t,
            sigma: 1.6,
        })
        .render(seed);
    GuideFrame::new(64, 64, data).unwrap()
}

#[test]
fn automatic_exposure_settles_on_the_target_snr() {
    let auto = AutoExposure {
        min_ms: 500,
        max_ms: 10_000,
        target_snr: 40.0,
    };
    let mut ms = auto.reset();
    let mut trace = Vec::new();
    for seed in 0..80 {
        let s = star::find(
            &exposed(ms, seed),
            15,
            32,
            32,
            FindMode::Centroid,
            DEFAULT_MIN_HFD,
            DEFAULT_MAX_HFD,
            0,
        );
        assert!(s.was_found(), "{ms} ms: {s:?}");
        trace.push((ms, s.snr));
        ms = auto.adjust(ms, s.snr);
    }
    // the last 30 frames: SNR near the target, the exposure inside the
    // range and steady
    let tail = &trace[50..];
    let mean_snr = tail.iter().map(|t| t.1).sum::<f64>() / tail.len() as f64;
    assert!((mean_snr - 40.0).abs() < 4.0, "{trace:?}");
    let (lo, hi) = tail
        .iter()
        .fold((u32::MAX, 0), |(lo, hi), t| (lo.min(t.0), hi.max(t.0)));
    assert!(lo > auto.min_ms && hi < auto.max_ms, "{trace:?}");
    assert!(f64::from(hi) / f64::from(lo) < 1.6, "{trace:?}");
}

#[test]
fn automatic_exposure_goes_long_when_the_star_is_lost() {
    let auto = AutoExposure::default();
    let mut rig = rig_with(None, None, 2);
    rig.select();
    let r = rig.step();
    let ms = auto.next(1500, &r);
    // a bright star: shorter
    assert!(ms < 1500, "{ms}");
    rig.transparency = 0.0;
    let r = rig.step();
    assert_eq!(auto.next(ms, &r), 5000);
}

#[test]
fn guiding_with_automatic_exposure_keeps_the_mass_check() {
    let auto = AutoExposure {
        min_ms: 500,
        max_ms: 4000,
        target_snr: 25.0,
    };
    let mut rig = rig_with(None, None, 6);
    rig.auto_exposure = true;
    rig.exposure_ms = auto.reset();
    rig.calibrate_and_guide();
    let mut exposures = Vec::new();
    let mut mass_changes = 0;
    for _ in 0..80 {
        let r = rig.step();
        mass_changes += r
            .events
            .iter()
            .filter(|e| matches!(e, GuiderEvent::StarLost(FindResult::MassChange)))
            .count();
        rig.exposure_ms = auto.next(rig.exposure_ms, &r);
        exposures.push(rig.exposure_ms);
    }
    // the bright star brings the exposure down, and the changing mass that
    // comes with it is not taken for a different star
    assert!(*exposures.last().unwrap() < 4000, "{exposures:?}");
    assert!(exposures.windows(2).any(|w| w[0] != w[1]));
    assert_eq!(mass_changes, 0, "{exposures:?}");
    // and a cloud that cuts the star's mass at a steady exposure is
    // still caught
    for _ in 0..10 {
        let r = rig.step();
        rig.exposure_ms = auto.next(rig.exposure_ms, &r);
    }
    let steady = rig.exposure_ms;
    rig.transparency = 0.3;
    let r = rig.step();
    assert_eq!(rig.exposure_ms, steady);
    assert!(
        r.events
            .iter()
            .any(|e| matches!(e, GuiderEvent::StarLost(FindResult::MassChange))),
        "{:?}",
        r.events
    );
}
