# tomoshibi

tomoshibi is a telescope autoguiding engine in Rust, ported from
[PHD2](https://github.com/OpenPHDGuiding/phd2). Guide camera frames go in,
and star measurements and mount corrections come out.

It is the guider for [PSF Capture](https://github.com/theatrus/psf-capture).
It is not PHD2, and the PHD2 developers do not support it.

The crate opens no device and reads no clock. Frames and time are inputs,
so the same code runs against a camera, a recording or a synthetic frame.

## Status

Early. tomoshibi cannot guide a telescope yet.

| Part | PHD2 source | State |
|---|---|---|
| Guide star measurement | `star.cpp` | Ported, tested on synthetic frames |
| Automatic star choice, single and multi-star | `star.cpp`, `image_math.cpp` | Ported, tested on synthetic frames |
| Identity, Hysteresis, ResistSwitch, Lowpass, Lowpass2 | `guide_algorithm_*.cpp` | Ported; Hysteresis and ResistSwitch checked against real PHD2 logs |
| Z-filter and its filter design | `guide_algorithm_zfilter.cpp`, `zfilterfactory.cpp` | Ported, unit tested |
| Running statistics for the Lowpass algorithms | `guiding_stats.cpp` | Ported in part |
| PHD2 guide log reader and replay | format of `guidinglog.cpp` | Written; not a port |
| Synthetic guide frames | none; original | `tomoshibi-synth` |
| The camera-to-mount transform, flips, and adjustment for declination, rotator and binning | `mount.cpp` | Ported, unit tested |
| Calibration and its sanity checks | `scope.cpp` | Ported, tested end to end on synthetic frames |
| A synthetic mount | none; original, covering what `gear_simulator.cpp` models | `tomoshibi-synth` |
| The guide loop and multi-star guiding | `guider*.cpp` | Not started |
| Backlash compensation, dither and settle | `backlash_comp.cpp`, `phdcontrol.cpp` | Not started |
| Predictive PEC | `guide_algorithm_gaussian_process.cpp` | Not started |

## Checked against PHD2

A PHD2 guide log records, for each frame, the error PHD2 measured on each
axis and the correction its algorithm returned, and its header records the
algorithm's settings. tomoshibi reads the log, feeds the logged errors to
its own algorithm with the logged settings, and compares the corrections.

On the eight guide logs in PHD2's own test data, the Hysteresis and
ResistSwitch corrections match PHD2's to the log's three decimal places
on 25,220 of 25,263 steps. Of the other 43:

- 18 are errors that the log rounds onto the minimum move, such as 0.150
  against a minimum move of 0.150. PHD2 saw a value just under it and made
  no correction, and the next step or two carry the difference in history.
- 25 are in one log where the RA settings were changed 119 times during
  the session, and each follows a setting change. The likely cause is
  PHD2 writing the log on another thread than the one that guides, so
  that a step and a change are logged in a different order than they
  happened. That is not confirmed.

Two of the logs are kept as a regression test.

The replay found one fault in the first port: PHD2 forgets Hysteresis's
last move when its aggression is changed, and the port did not.

Lowpass, Lowpass2 and the Z-filter have no PHD2 log to check against yet.
Star measurement and star choice are checked against synthetic frames,
not yet against PHD2 on the same frames.

PHD2's test data has no calibration runs, so calibration is not yet
checked against PHD2's own output.

To replay a log of your own:

```sh
cargo run --example replay_log -- PHD2_GuideLog_2026-01-02_200000.txt
```

## Calibration on synthetic frames

A synthetic mount moves the star under guide pulses, with backlash, drift,
periodic error and seeing if asked. Each frame is rendered, the star is
measured, and the calibrator chooses the next pulse. The tests check the
angles and rates calibration recovers against the mount's true ones, then
use the result to guide a displaced star back to its lock position. They
cover:

- an ideal mount, to within 1 degree and 3%
- drift, periodic error and seeing, to within 4 degrees and 12%
- Dec backlash, which is cleared before the Dec rate is measured
- backlash too large to recover, which gives the little-South-movement
  advisory
- reversed RA or Dec wiring, which gives odd parity and still guides
- a dead RA axis and a dead Dec axis, which fail as PHD2 fails
- Dec guiding off, which skips the Dec calibration
- skewed axes, which fail the orthogonality check, and the option to assume
  perpendicular axes
- a meridian flip and a slew to another declination, after which the
  adjusted calibration still guides

## Crates

- **`tomoshibi`**: the engine.
- **`tomoshibi-synth`**: synthetic guide frames with known star positions,
  from a seed, and a synthetic mount with virtual time. It contains no PHD2
  code.

## How the port is done

The port reproduces PHD2's behaviour before it improves on it. Each ported
file names the PHD2 file and commit it came from, and documents any
difference. PHD2 was read at commit 9174a18 (2026-11-16, 2.6.14dev1).

These behaviours look odd but are PHD2's, and are kept:

- With the camera's saturation level unknown, a star whose three brightest
  pixels are nearly equal is reported as saturated.
- Lowpass2 keeps its current aggressiveness when given a negative one.
- Hysteresis forgets its last move when its aggression is set, and in no
  other setter.
- Automatic star choice drops a peak whose brightness exactly equals one
  already kept.
- Calibration checks its step count before adding to it, so 61 West or
  North pulses go out before it gives up, not 60.
- The image scale check after a binning change uses integer division, so a
  change from binning 2 to 3 is not caught, though the rates are adjusted.

Where the port differs from PHD2, the code says so. So far:

- With Dec guiding off, calibration finishes on the frame after the East
  moves; PHD2 finishes one frame later.
- Calibration and the transform report advisories as values, where PHD2
  shows alerts. The caller decides what to show.

## Build and test

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Licence

BSD 3-Clause; see `LICENSE`. The ported code remains under the copyright of
PHD2's authors, whose licence texts are in `LICENSES/PHD2.txt`. The two PHD2
guide logs used as test data are under the licence in
`LICENSES/PHD2-MPI-IS-GP.txt`. `NOTICE.md` lists each ported file with its
source and copyright holders.
