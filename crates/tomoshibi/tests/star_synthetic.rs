//! Star finding against synthetic frames, where the true position of every
//! star is known.

use tomoshibi::star::{self, DEFAULT_MAX_HFD, DEFAULT_MIN_HFD, DEFAULT_SEARCH_REGION};
use tomoshibi::{FindMode, FindResult, GuideFrame, Rect, Star};
use tomoshibi_synth::{Scene, StarSpec};

const W: usize = 96;
const H: usize = 96;

fn frame(scene: &Scene, seed: u64) -> GuideFrame {
    GuideFrame::new(scene.width, scene.height, scene.render(seed)).unwrap()
}

fn find_at(frame: &GuideFrame, x: i32, y: i32) -> Star {
    star::find(
        frame,
        DEFAULT_SEARCH_REGION,
        x,
        y,
        FindMode::Centroid,
        DEFAULT_MIN_HFD,
        DEFAULT_MAX_HFD,
        0,
    )
}

fn star_at(x: f64, y: f64) -> StarSpec {
    StarSpec {
        x,
        y,
        flux: 40_000.0,
        sigma: 1.6,
    }
}

#[test]
fn finds_a_noiseless_star_at_every_sub_pixel_offset() {
    let mut worst = 0.0_f64;
    for ix in 0..10 {
        for iy in 0..10 {
            let x = 48.0 + f64::from(ix) / 10.0;
            let y = 47.0 + f64::from(iy) / 10.0;
            let scene = Scene::new(W, H, 500.0).with_star(star_at(x, y));
            // The camera's limit is given. Without it, the flat-top test
            // calls a noiseless star saturated when it sits exactly between
            // pixels, because its brightest pixels are then equal.
            let s = star::find(
                &frame(&scene, 0),
                DEFAULT_SEARCH_REGION,
                45,
                50,
                FindMode::Centroid,
                DEFAULT_MIN_HFD,
                DEFAULT_MAX_HFD,
                60_000,
            );
            assert_eq!(s.result, FindResult::Ok, "at ({x}, {y})");
            let err = ((s.x - x).powi(2) + (s.y - y).powi(2)).sqrt();
            worst = worst.max(err);
        }
    }
    assert!(worst < 0.02, "worst centroid error {worst} px");
}

#[test]
fn finds_a_noisy_star_within_a_tenth_of_a_pixel() {
    let (x, y) = (40.37, 52.81);
    let scene = Scene::new(W, H, 800.0)
        .with_noise(8.0, 1.0)
        .with_star(star_at(x, y));

    let mut sum_sq = 0.0;
    let runs = 200;
    for seed in 0..runs {
        let s = find_at(&frame(&scene, seed), 42, 50);
        assert_eq!(s.result, FindResult::Ok, "seed {seed}");
        let err2 = (s.x - x).powi(2) + (s.y - y).powi(2);
        assert!(err2.sqrt() < 0.25, "seed {seed}: error {} px", err2.sqrt());
        sum_sq += err2;
    }
    let rms = (sum_sq / runs as f64).sqrt();
    assert!(rms < 0.1, "rms centroid error {rms} px");
}

#[test]
fn measures_mass_snr_and_hfd() {
    let spec = star_at(48.0, 48.0);
    let scene = Scene::new(W, H, 500.0).with_star(spec);
    let s = find_at(&frame(&scene, 0), 48, 48);

    assert_eq!(s.result, FindResult::Ok);
    // the centroid only counts pixels 3 sigma over background, so a little
    // of the faint wing is lost
    assert!(s.mass > 0.97 * spec.flux && s.mass <= 1.001 * spec.flux);
    // a Gaussian's half-flux diameter is 2.355 sigma
    let expected_hfd = 2.355 * spec.sigma;
    assert!(
        (s.hfd - expected_hfd).abs() < 0.3,
        "hfd {} against {expected_hfd}",
        s.hfd
    );
    assert!(s.snr > 100.0);
    assert!(s.peak > 500);
}

#[test]
fn a_brighter_star_has_a_higher_snr() {
    let noisy = |flux: f64| {
        let scene = Scene::new(W, H, 800.0)
            .with_noise(8.0, 1.0)
            .with_star(StarSpec {
                x: 48.3,
                y: 48.6,
                flux,
                sigma: 1.6,
            });
        find_at(&frame(&scene, 3), 48, 48)
    };
    let faint = noisy(4_000.0);
    let bright = noisy(40_000.0);
    assert!(faint.was_found() && bright.was_found());
    assert!(bright.snr > 2.0 * faint.snr);
}

#[test]
fn an_empty_noisy_field_has_no_star() {
    let scene = Scene::new(W, H, 800.0).with_noise(8.0, 1.0);
    for seed in 0..50 {
        let s = find_at(&frame(&scene, seed), 48, 48);
        assert!(!s.was_found(), "seed {seed}: {:?}", s.result);
        // the position stays where the search started
        if matches!(s.result, FindResult::LowMass | FindResult::LowSnr) {
            assert_eq!((s.x, s.y), (48.0, 48.0));
        }
    }
}

#[test]
fn a_flat_field_is_low_mass() {
    let scene = Scene::new(W, H, 500.0);
    let s = find_at(&frame(&scene, 0), 48, 48);
    assert_eq!(s.result, FindResult::LowMass);
    assert_eq!(s.hfd, 0.0);
}

#[test]
fn a_hot_pixel_is_rejected_as_too_small() {
    let scene = Scene::new(W, H, 500.0)
        .with_noise(4.0, 0.0)
        .with_hot_pixel(50, 46, 30_000);
    let s = find_at(&frame(&scene, 1), 48, 48);
    assert_eq!(s.result, FindResult::LowHfd);
}

#[test]
fn a_bloated_star_is_rejected_as_too_large() {
    let scene = Scene::new(W, H, 500.0).with_star(StarSpec {
        x: 48.0,
        y: 48.0,
        flux: 400_000.0,
        sigma: 5.0,
    });
    let s = star::find(
        &frame(&scene, 0),
        DEFAULT_SEARCH_REGION,
        48,
        48,
        FindMode::Centroid,
        DEFAULT_MIN_HFD,
        6.0,
        0,
    );
    assert_eq!(s.result, FindResult::HighHfd);
}

#[test]
fn a_clipped_star_is_saturated_and_still_found() {
    let scene = Scene::new(W, H, 500.0)
        .with_saturation(4_000)
        .with_star(StarSpec {
            x: 48.2,
            y: 47.9,
            flux: 400_000.0,
            sigma: 1.6,
        });
    let f = frame(&scene, 0);

    // with the camera's limit unknown, the flat top gives it away
    let s = find_at(&f, 48, 48);
    assert_eq!(s.result, FindResult::Saturated);
    assert!(s.was_found());

    // with the limit known
    let known = star::find(
        &f,
        DEFAULT_SEARCH_REGION,
        48,
        48,
        FindMode::Centroid,
        DEFAULT_MIN_HFD,
        DEFAULT_MAX_HFD,
        4_000,
    );
    assert_eq!(known.result, FindResult::Saturated);
}

#[test]
fn an_unclipped_star_is_not_saturated_when_the_limit_is_known() {
    let scene = Scene::new(W, H, 500.0).with_star(star_at(48.0, 48.0));
    let s = star::find(
        &frame(&scene, 0),
        DEFAULT_SEARCH_REGION,
        48,
        48,
        FindMode::Centroid,
        DEFAULT_MIN_HFD,
        DEFAULT_MAX_HFD,
        60_000,
    );
    assert_eq!(s.result, FindResult::Ok);
}

#[test]
fn a_noiseless_star_between_pixels_trips_the_flat_top_test() {
    // PHD2's behaviour, kept: with the camera's limit unknown, equal
    // brightest pixels read as a flat top. Real frames have noise.
    let scene = Scene::new(W, H, 500.0).with_star(star_at(48.5, 47.5));
    let s = find_at(&frame(&scene, 0), 48, 48);
    assert_eq!(s.result, FindResult::Saturated);
    assert!((s.x - 48.5).abs() < 0.02 && (s.y - 47.5).abs() < 0.02);
}

#[test]
fn a_star_outside_the_search_region_is_not_found() {
    let scene = Scene::new(W, H, 500.0).with_star(star_at(80.0, 80.0));
    let s = find_at(&frame(&scene, 0), 20, 20);
    assert!(!s.was_found());
}

#[test]
fn picks_the_brighter_of_two_stars_in_the_region() {
    let scene = Scene::new(W, H, 500.0)
        .with_star(StarSpec {
            x: 44.0,
            y: 48.0,
            flux: 10_000.0,
            sigma: 1.6,
        })
        .with_star(StarSpec {
            x: 56.5,
            y: 50.25,
            flux: 60_000.0,
            sigma: 1.6,
        });
    let s = find_at(&frame(&scene, 0), 48, 48);
    assert_eq!(s.result, FindResult::Ok);
    assert!((s.x - 56.5).abs() < 0.05 && (s.y - 50.25).abs() < 0.05);
}

#[test]
fn a_position_off_the_frame_is_an_error() {
    let scene = Scene::new(W, H, 500.0).with_star(star_at(48.0, 48.0));
    let s = find_at(&frame(&scene, 0), 500, 500);
    assert_eq!(s.result, FindResult::Error);
    assert_eq!((s.mass, s.snr, s.hfd), (0.0, 0.0, 0.0));
}

#[test]
fn a_star_near_the_frame_edge_does_not_read_outside_it() {
    for &(x, y) in &[(1.4, 1.2), (94.3, 2.0), (2.2, 94.1), (94.6, 94.4)] {
        let scene = Scene::new(W, H, 500.0).with_star(star_at(x, y));
        let s = find_at(&frame(&scene, 0), x as i32, y as i32);
        // found or not, the call returns
        let _ = s.was_found();
    }
}

#[test]
fn the_search_stays_inside_a_subframe() {
    let scene = Scene::new(W, H, 500.0)
        .with_star(star_at(30.4, 30.7))
        .with_star(StarSpec {
            x: 60.0,
            y: 60.0,
            flux: 200_000.0,
            sigma: 1.6,
        });
    let mut f = frame(&scene, 0);
    f.set_subframe(Some(Rect {
        x: 10,
        y: 10,
        width: 40,
        height: 40,
    }))
    .unwrap();

    let s = find_at(&f, 30, 30);
    assert_eq!(s.result, FindResult::Ok);
    assert!((s.x - 30.4).abs() < 0.05 && (s.y - 30.7).abs() < 0.05);

    // The bright star is outside the subframe. A search from its position
    // is cut to the subframe's edge and finds nothing there.
    assert!(!find_at(&f, 60, 60).was_found());
    // A search that does not reach the subframe at all is an error.
    assert_eq!(find_at(&f, 80, 80).result, FindResult::Error);
}

#[test]
fn peak_mode_returns_the_brightest_pixel() {
    let scene = Scene::new(W, H, 500.0).with_star(star_at(48.2, 47.9));
    let f = frame(&scene, 0);
    let s = star::find(
        &f,
        DEFAULT_SEARCH_REGION,
        48,
        48,
        FindMode::Peak,
        DEFAULT_MIN_HFD,
        DEFAULT_MAX_HFD,
        0,
    );
    assert!(s.was_found());
    assert_eq!((s.x, s.y), (48.0, 48.0));
    assert_eq!(s.peak, *f.data().iter().max().unwrap());
}

#[test]
fn find_near_truncates_the_position() {
    let scene = Scene::new(W, H, 500.0).with_star(star_at(48.0, 48.0));
    let f = frame(&scene, 0);
    let a = star::find_near(
        &f,
        DEFAULT_SEARCH_REGION,
        47.9,
        48.9,
        FindMode::Centroid,
        DEFAULT_MIN_HFD,
        DEFAULT_MAX_HFD,
        0,
    );
    let b = find_at(&f, 47, 48);
    assert_eq!(a, b);
}
