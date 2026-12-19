//! Automatic star choice against synthetic frames.

use tomoshibi::autofind::{AutoFindError, AutoFindParams, Downsample, Saturation, auto_find};
use tomoshibi::{GuideFrame, Rect};
use tomoshibi_synth::{Scene, StarSpec};

const W: usize = 320;
const H: usize = 240;

fn frame(scene: &Scene, seed: u64) -> GuideFrame {
    GuideFrame::new(scene.width, scene.height, scene.render(seed)).unwrap()
}

fn star(x: f64, y: f64, flux: f64) -> StarSpec {
    StarSpec {
        x,
        y,
        flux,
        sigma: 1.6,
    }
}

fn sky() -> Scene {
    Scene::new(W, H, 800.0).with_noise(8.0, 1.0)
}

fn multi() -> AutoFindParams {
    AutoFindParams {
        max_stars: 12,
        ..AutoFindParams::default()
    }
}

#[test]
fn picks_the_brightest_unsaturated_star() {
    let scene = sky()
        .with_star(star(80.3, 60.7, 8_000.0))
        .with_star(star(200.6, 150.2, 30_000.0))
        .with_star(star(250.1, 70.4, 4_000.0));
    let r = auto_find(&frame(&scene, 1), &AutoFindParams::default()).unwrap();

    assert_eq!(r.stars.len(), 1);
    let s = &r.stars[0].star;
    assert!(
        (s.x - 200.6).abs() < 0.2 && (s.y - 150.2).abs() < 0.2,
        "{s:?}"
    );
    assert!((r.primary.0 - 200).abs() <= 1 && (r.primary.1 - 150).abs() <= 1);
    assert_eq!(r.saturation_level, 65535);
}

#[test]
fn skips_hot_pixels() {
    let mut scene = sky().with_star(star(150.4, 120.6, 6_000.0));
    for (x, y) in [(40, 40), (100, 200), (280, 30), (220, 180)] {
        scene = scene.with_hot_pixel(x, y, 60_000);
    }
    let r = auto_find(&frame(&scene, 2), &AutoFindParams::default()).unwrap();
    let s = &r.stars[0].star;
    assert!(
        (s.x - 150.4).abs() < 0.3 && (s.y - 120.6).abs() < 0.3,
        "{s:?}"
    );
}

#[test]
fn prefers_a_star_below_saturation() {
    let scene = sky()
        .with_saturation(20_000)
        .with_star(star(100.0, 100.0, 600_000.0))
        .with_star(star(220.0, 160.0, 20_000.0));
    let params = AutoFindParams {
        saturation: Saturation::ByAdu(20_000),
        ..AutoFindParams::default()
    };
    let r = auto_find(&frame(&scene, 3), &params).unwrap();
    let s = &r.stars[0].star;
    assert!((s.x - 220.0).abs() < 0.3, "{s:?}");
}

#[test]
fn detects_saturation_from_a_flat_topped_star() {
    let scene = sky()
        .with_saturation(20_000)
        .with_star(star(100.0, 100.0, 600_000.0))
        .with_star(star(220.0, 160.0, 20_000.0));
    let params = AutoFindParams {
        saturation: Saturation::Detect,
        ..AutoFindParams::default()
    };
    let r = auto_find(&frame(&scene, 3), &params).unwrap();
    assert_eq!(r.saturation_level, 20_000);
    assert!((r.stars[0].star.x - 220.0).abs() < 0.3);
}

#[test]
fn drops_a_close_pair_of_similar_stars() {
    // closer than the search region plus 5, so both go
    let scene = sky()
        .with_star(star(100.0, 100.0, 20_000.0))
        .with_star(star(112.0, 104.0, 18_000.0))
        .with_star(star(240.0, 170.0, 6_000.0));
    let r = auto_find(&frame(&scene, 4), &AutoFindParams::default()).unwrap();
    assert!((r.stars[0].star.x - 240.0).abs() < 0.3);
}

#[test]
fn a_dim_neighbour_does_not_remove_a_bright_star() {
    let scene = sky()
        .with_star(star(100.0, 100.0, 40_000.0))
        .with_star(star(112.0, 104.0, 3_000.0));
    let r = auto_find(&frame(&scene, 5), &AutoFindParams::default()).unwrap();
    assert!((r.stars[0].star.x - 100.0).abs() < 0.3);
}

#[test]
fn keeps_away_from_the_edge() {
    let scene = sky()
        .with_star(star(10.0, 120.0, 60_000.0))
        .with_star(star(160.0, 120.0, 8_000.0));
    let r = auto_find(&frame(&scene, 6), &AutoFindParams::default()).unwrap();
    assert!((r.stars[0].star.x - 160.0).abs() < 0.3);

    // with the calibration distance added, a star 30 px in is too close
    let scene = sky().with_star(star(30.0, 120.0, 20_000.0));
    let params = AutoFindParams {
        extra_edge_allowance: 25,
        ..AutoFindParams::default()
    };
    assert_eq!(
        auto_find(&frame(&scene, 6), &params),
        Err(AutoFindError::NoStar)
    );
}

#[test]
fn lists_secondary_stars_for_multi_star_guiding() {
    let positions = [
        (60.2, 50.3, 30_000.0),
        (150.7, 60.1, 20_000.0),
        (250.4, 55.8, 15_000.0),
        (70.9, 180.2, 12_000.0),
        (180.3, 170.6, 10_000.0),
        (270.5, 190.4, 8_000.0),
    ];
    let mut scene = sky();
    for &(x, y, f) in &positions {
        scene = scene.with_star(star(x, y, f));
    }
    let r = auto_find(&frame(&scene, 7), &multi()).unwrap();

    assert_eq!(r.stars.len(), positions.len());
    // the primary first, then by brightness
    for (found, &(x, y, _)) in r.stars.iter().zip(&positions) {
        assert!(
            (found.star.x - x).abs() < 0.3 && (found.star.y - y).abs() < 0.3,
            "{found:?} vs ({x}, {y})"
        );
    }
    assert_eq!(r.stars[0].offset_from_primary, (0.0, 0.0));
    let (px, py) = (f64::from(r.primary.0), f64::from(r.primary.1));
    for f in &r.stars[1..] {
        assert!((f.offset_from_primary.0 - (f.reference.0 - px)).abs() < 1e-9);
        assert!((f.offset_from_primary.1 - (f.reference.1 - py)).abs() < 1e-9);
    }
}

#[test]
fn the_list_is_cut_to_the_limit() {
    let mut scene = sky();
    for i in 0..5 {
        for j in 0..3 {
            let flux = 5_000.0 + 1_000.0 * f64::from(i * 3 + j);
            scene = scene.with_star(star(
                40.0 + 60.0 * f64::from(i),
                50.0 + 70.0 * f64::from(j),
                flux,
            ));
        }
    }
    let params = AutoFindParams {
        max_stars: 4,
        ..AutoFindParams::default()
    };
    let r = auto_find(&frame(&scene, 8), &params).unwrap();
    assert_eq!(r.stars.len(), 4);
}

#[test]
fn an_empty_sky_has_no_star() {
    assert_eq!(
        auto_find(&frame(&sky(), 9), &AutoFindParams::default()),
        Err(AutoFindError::NoStar)
    );
}

#[test]
fn a_region_of_interest_limits_the_search() {
    let scene = sky()
        .with_star(star(60.0, 60.0, 40_000.0))
        .with_star(star(240.0, 170.0, 10_000.0));
    let params = AutoFindParams {
        roi: Some(Rect {
            x: 160,
            y: 100,
            width: 150,
            height: 130,
        }),
        ..AutoFindParams::default()
    };
    let r = auto_find(&frame(&scene, 10), &params).unwrap();
    assert!((r.stars[0].star.x - 240.0).abs() < 0.3);

    let tiny = AutoFindParams {
        roi: Some(Rect {
            x: 10,
            y: 10,
            width: 10,
            height: 10,
        }),
        ..AutoFindParams::default()
    };
    assert_eq!(
        auto_find(&frame(&scene, 10), &tiny),
        Err(AutoFindError::RoiTooSmall)
    );
}

#[test]
fn a_subframe_is_refused() {
    let mut f = frame(&sky(), 11);
    f.set_subframe(Some(Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 100,
    }))
    .unwrap();
    assert_eq!(
        auto_find(&f, &AutoFindParams::default()),
        Err(AutoFindError::Subframe)
    );
}

#[test]
fn downsampling_still_finds_the_star() {
    // a fine pixel scale selects 2x downsampling
    let scene = Scene::new(W, H, 800.0)
        .with_noise(8.0, 1.0)
        .with_star(StarSpec {
            x: 170.3,
            y: 110.8,
            flux: 60_000.0,
            sigma: 3.0,
        });
    let params = AutoFindParams {
        downsample: Downsample::Auto { pixel_scale: 0.4 },
        ..AutoFindParams::default()
    };
    let r = auto_find(&frame(&scene, 12), &params).unwrap();
    let s = &r.stars[0].star;
    assert!(
        (s.x - 170.3).abs() < 0.3 && (s.y - 110.8).abs() < 0.3,
        "{s:?}"
    );
    // the peak position is on the full-size frame
    assert!((r.primary.0 - 170).abs() <= 2 && (r.primary.1 - 111).abs() <= 2);
}
