# tomoshibi

tomoshibi is a telescope autoguiding engine in Rust, ported from
[PHD2](https://github.com/OpenPHDGuiding/phd2). Guide camera frames go in,
and star measurements and mount corrections come out.

It is the guider for [PSF Capture](https://github.com/theatrus/psf-capture).
It is not PHD2, and the PHD2 developers do not support it.

The crate opens no device and reads no clock. Frames and time are inputs,
so the same code runs against a camera, a recording or a synthetic frame.

## Status

Early. tomoshibi guides the synthetic mount from end to end; it has not
guided a real telescope.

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
| The guide loop: star tracking, lost stars, mass and jump checks, pause | `guider.cpp`, `guider_multistar.cpp` | Ported, tested end to end on synthetic frames |
| Multi-star guiding | `guider_multistar.cpp` | Ported, tested end to end on synthetic frames |
| Guide steps: algorithms, pulse limits, Dec guide mode | `mount.cpp`, `scope.cpp` | Ported, unit tested and tested end to end |
| Dither, and fast recentering after a dither | `guider.cpp`, `myframe.cpp` | Ported, tested end to end on synthetic frames |
| Settling, and the guide and dither requests that wait for it | `phdcontrol.cpp` | Ported, tested end to end on synthetic frames |
| Dec backlash compensation and its pulse adjustment | `backlash_comp.cpp` | Ported, unit tested and tested end to end |
| Lock position shift for comets | `guider.cpp`, `point.h` | Ported, tested end to end on synthetic frames |
| Backlash measurement, from the Guiding Assistant | `backlash_comp.cpp` | Ported, unit tested and tested end to end |
| Predictive PEC, the Gaussian-process guide algorithm | `guide_algorithm_gaussian_process.cpp`, `contributions/MPI_IS_gaussian_process/` | Ported; passes PHD2's own tests, and tested end to end on synthetic frames |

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

### Predictive PEC against PHD2's tests

PHD2's Gaussian-process code comes with its own tests, and they are ported
with their data: finding a sine's period, interpolating it, on uneven
times, and on a real log (483 s); predicting a sine, through a short-term
disturbance, and a linear drift; smoothing the period estimate; and a log
that once gave a NaN. All pass with PHD2's tolerances.

PHD2 also replays eight recorded guide logs, rebuilding the model from
the log up to each frame, and requires its RMS to beat Hysteresis. The
port beats it on all eight: by 1.6%, 0.3%, 9.1%, 6.1%, 3.8%, 2.8%, 7.7%
and 6.1%. Five of the logs are kept as tests; the three largest were run
once from PHD2's tree.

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

## Guiding on synthetic frames

The guider is given rendered frames from the synthetic mount, and its
pulses are applied to the mount. It chooses a star, calibrates, and guides.
The tests measure the guiding RMS from the mount's true pointing, which
excludes the seeing in the frames.

On a mount with drift, 6 arc-seconds of periodic error over 300 s and
0.5 arc-seconds of seeing, at 1.5 arc-seconds per pixel and 2 s exposures,
PHD2's default algorithms hold it to 0.38 to 0.48 px RMS over 11 seeds,
against 4.2 px unguided. With seven stars that each wander by 0.6 px,
multi-star guiding gives 0.43 to 0.75 px against 0.70 to 0.79 px with one
star, better on 7 of 8 seeds and level on the eighth.

The tests also cover:

- the first frame of guiding, which only locks on the star
- RA-only guiding, which sends no Dec pulses
- pulses cut at the maximum length, with PHD2's warning after a run of them
- a cloud: lost frames, no pulses, and the star picked up again
- a jump in star mass, which drops the frame
- pausing, which stops guide steps, and resuming, which clears history
- a star lost before guiding, which is looked for where it was

## Dithering and settling on synthetic frames

The tests drive PHD2's controller as an imaging program does: a guide
request chooses a star, calibrates and settles; a dither request moves the
lock position and settles again. Settling means the guide error stays
within a tolerance for a settle time, before a timeout.

After a random dither of up to 20 px, fast recentering moves the mount in
steps of 0.7 of the search region, and guiding settles within 1.5 px
in 4 to 7 frames on each of 10 seeds. On a mount with 6 arc-seconds (4 px)
of Dec backlash, a Dec dither that reverses direction ends its recentering
2.8 to 4.2 px short without backlash compensation, and 0.10 to 0.44 px off
with an 800 ms compensation pulse, over 10 seeds.

The tests also cover:

- settling without fast recentering, through the guide algorithms
- a settle that times out, after which guiding carries on
- dithers in RA alone when Dec guiding is off
- a one-way Dec guide mode, lifted to both ways while settling and
  restored after, and a dither in RA alone when settling is turned off
- a dither that would leave the frame, reflected back onto it
- guiding stopped while settling, a dither while not guiding, a second
  request while one is in progress, and an abort
- a forced recalibration
- backlash compensation turned off by a one-way Dec guide mode

## Lock shift and backlash measurement on synthetic frames

With lock shift on, the lock position moves at a set rate, in camera
pixels or in RA and Dec arc-seconds an hour, to follow a comet; the mount
follows it to within 0.6 px. A shift that leaves the frame turns itself
off, as in PHD2.

The backlash measurement clears Dec backlash going North, steps North for
8 s, steps back South, and measures how long the South moves take to get
going. On the synthetic mount with 4 px of Dec slack and no seeing, it
reads 2.8 to 3.0 px over 10 seeds, against 2.875 px from PHD2's formula
on an ideal axis: PHD2 counts a South step of 90% of the North step as
moving, so it reads low by design and calls the result a seed for
compensation. With 0.2 arc-seconds of seeing it reads 2.3 to 3.5 px.

## Predictive PEC on synthetic frames

The synthetic mount is given 15 arc-seconds (10 px) of periodic error over
480 s and 0.3 arc-seconds of seeing, and guided for 1200 s from PHD2's
default period of 200 s.

| | Hysteresis | Predictive PEC |
|---|---|---|
| RA RMS over the next 600 s, seeds 1 to 5 | 0.19 to 0.20 px | 0.12 to 0.15 px |
| RA error after losing the star for 12 s where the error changes fastest, seeds 1 to 6 | 1.5 to 1.8 px | 0.01 to 0.61 px |

With the star lost, Predictive PEC keeps correcting from its prediction,
as in PHD2; Hysteresis makes no move. After a 5 px dither the model is
kept, and guiding settles in 5 frames and returns to 0.11 to 0.14 px.

With 0.8 arc-seconds of seeing the gain is smaller: 0.30 to 0.35 px
against 0.35 to 0.39 px, and even on one seed of five.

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
- Predictive PEC averages its data onto 5 s cells counted from the start of
  the model and keeps only the first 2048. After about 2.8 hours without a
  reset it stops learning from new data. Once its raw buffer of 8192
  frames wraps, the cells before the oldest frame are filled by
  interpolating from zero.
- Predictive PEC chooses the data to fit around a time that leaves out
  the gear time a dither added, though the data and the prediction
  include it.

Where the port differs from PHD2, the code says so. So far:

- With Dec guiding off, calibration finishes on the frame after the East
  moves; PHD2 finishes one frame later.
- Calibration, the transform and the guide loop report advisories and
  events as values, where PHD2 shows alerts. The caller decides what to
  show.
- Time comes with each frame. PHD2's mass check, jump check and lost-star
  timeout read the clock.
- PHD2's pulse limit warning waits out a 2-minute grace period; the port
  flags the run and leaves the wait to the caller.
- The mass check does not support automatic exposure.
- The controller takes guide and dither requests between frames and
  carries them on from the next frame, so it chooses a star from the next
  frame rather than the last.
- When calibration fails during a guide request, PHD2's controller waits
  until the client gives up; the port's reports the failure.
- The controller sees guiding stop and ends a settle, where PHD2 hears of
  it from its stop command.
- Random dithers come from a seeded generator, so a run can be repeated.
- PHD2's sticky lock position option, adaptive optics and second mount
  are not ported.
- Lock shift, the backlash measurement and Predictive PEC take time from
  the frames, where PHD2 reads the clock. Predictive PEC takes the time
  guiding stopped from the last frame.
- Predictive PEC gets the frame's time, exposure, star SNR, RA rate and
  pointing through a call on every algorithm each frame, where PHD2's
  reads them from its globals.
- Predictive PEC's matrix solver and FFT are written out in place of
  Eigen's. The solver follows Eigen's pivoted LDLT; results differ from
  PHD2's by rounding.
- When a dither over-runs Predictive PEC's grid on a frame with no star,
  PHD2's model throws and the exception escapes; the port resets the
  model and makes no correction.
- Predictive PEC needs the RA guide speed to turn a dither into gear time.
  Without a calibration the port takes a dither as no shift.

## Build and test

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Licence

BSD 3-Clause; see `LICENSE`. The ported code remains under the copyright of
PHD2's authors, whose licence texts are in `LICENSES/PHD2.txt`. The
Gaussian-process code PHD2 took from the Max Planck Society is under the
licence in `LICENSES/MPI-IS-GP.txt`. The PHD2 guide logs and data used as
test data are under the licence in `LICENSES/PHD2-MPI-IS-GP.txt`.
`NOTICE.md` lists each ported file with its source and copyright holders.
