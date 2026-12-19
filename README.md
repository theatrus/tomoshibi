# tomoshibi

tomoshibi is a telescope autoguiding engine in Rust, ported from
[PHD2](https://github.com/OpenPHDGuiding/phd2). Guide camera frames go in,
and star measurements and mount corrections come out.

It is the guider for [PSF Capture](https://github.com/theatrus/psf-capture).
It is not PHD2, and the PHD2 developers do not support it.

The engine opens no device and reads no clock. Frames and time are inputs,
so the same code runs against a camera, a recording or a synthetic frame.
`tomoshibi-runtime` runs it against a camera and a guide output through two
small traits, and `tomoshibi-server` lets programs written for PHD2 drive it
over PHD2's own protocol. `tomoshibi-phd2` puts them together as a program
NINA can start in place of PHD2, with cameras through
[PulsarFab regain](https://github.com/pulsarfab/regain).

## Status

Early. tomoshibi guides the synthetic mount from end to end; it has not
guided a real telescope.

| Part | PHD2 source | State |
|---|---|---|
| Guide star measurement | `star.cpp` | Ported, tested on synthetic frames |
| Automatic star choice, single and multi-star | `star.cpp`, `image_math.cpp` | Ported, tested on synthetic frames |
| Identity, Hysteresis, ResistSwitch, Lowpass, Lowpass2 | `guide_algorithm_*.cpp` | Ported; Hysteresis and ResistSwitch checked against real PHD2 logs |
| Z-filter and its filter design | `guide_algorithm_zfilter.cpp`, `zfilterfactory.cpp` | Ported, unit tested |
| Running statistics and filters | `guiding_stats.cpp` | Ported, unit tested |
| PHD2 guide log reader and replay | format of `guidinglog.cpp` | Written; not a port |
| Calibration step calculator, new-profile wizard settings, calibration assistant (where to calibrate, setup check, grading) | `calstep_dialog.cpp`, `profile_wizard.cpp`, `calibration_assistant.cpp`, `scope.cpp` | Ported, unit tested; the assistant's slews come back as a plan |
| Rig profiles and mount-type presets | none; original | Unit tested; serialisable with the `serde` feature |
| Setup expert: calibrate, grade, measure, apply | none; original, built on the ported parts | Tested end to end on synthetic worm-gear, strain-wave and encoder mounts |
| PHD2 guide log writer, with the settings summaries in its headers | `guidinglog.cpp`, and `GetSettingsSummary` in `myframe.cpp`, `camera.cpp`, `mount.cpp`, `scope.cpp`, `guider_multistar.cpp` and the algorithms | Ported; its logs read back and replay exactly, tested end to end on synthetic frames |
| Frame pipeline: dark library, defect maps and their builder, the colour pass, software binning, noise reduction, frame statistics | `image_math.cpp`, `camera.cpp`, `darks_dialog.cpp`, `Refine_DefMap.cpp`, `usImage.cpp`, `worker_thread.cpp` | Ported, unit tested and tested end to end on synthetic frames |
| Automatic exposure, time lapse and variable delay | `myframe.cpp`, `guider_multistar.cpp` | Ported, unit tested and tested end to end |
| Saving and restoring the calibration, with the guide speed and pixel size checks | `mount.cpp`, `myframe.cpp`, `guider.cpp` | Ported; serialisable with the `serde` feature; tested end to end, including across a meridian flip |
| The frame loop, commands and events, camera timeouts and reconnects, failed and refused pulses, dark and defect map runs | `myframe.cpp`, `myframe_events.cpp`, `camera.cpp`, `guider.cpp` | `tomoshibi-runtime`; the fault handling is ported, the loop around it original; whole sessions tested on a synthetic rig |
| The event server: JSON-RPC methods and events over TCP | `event_server.cpp` | `tomoshibi-server`; ported, tested over TCP against a synthetic session |
| A guider program NINA starts in place of PHD2: regain, ASCOM and Alpaca cameras; ASCOM and Alpaca mounts; saved profiles | `cam_ascom.cpp`, `scope_ascom.cpp` for the ASCOM devices | `tomoshibi-phd2`, `tomoshibi-ascom`; tested as NINA drives PHD2 on the synthetic rig and regain's simulated camera, and against the ASCOM simulators and OmniSimulator; not yet with real NINA or real equipment |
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
| Guiding Assistant: measurements and recommendations | `guiding_assistant.cpp` | Ported, unit tested and tested end to end; its dialog and saved history are left to the caller |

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

## Guiding Assistant on synthetic frames

The Guiding Assistant turns the guide output off and lets the star wander.
On the synthetic mount it sampled 150 s with 0.05 arc-seconds a second of
Dec drift (2 px a minute at 1.5"/px), 0.5 arc-seconds of seeing, RA drift
and 4 arc-seconds of periodic error, at declination 20, over 6 seeds:

| | Mount | Measured |
|---|---|---|
| Dec drift | 2.0 px/min | 2.06 to 2.17 px/min |
| Polar alignment error | 12.2' | 12.6' to 13.2' |
| High-pass RMS, RA and Dec | 0.33 px of seeing | 0.12 to 0.19 px |

Without the RA drift and periodic error, Dec drift reads 1.97 to 2.08
px/min; a little RA motion finds its way into Dec through the
calibration. PHD2's 1 s high-pass filter keeps about 0.4 of white noise at
a 2 s cadence, which is what the RMS shows.

Min-move comes from the spread of Dec about its fitted line. On three
seeds it is 0.55 to 0.60 px, 1.65 times the seeing rounded up, as PHD2
intends. On the other three, PHD2's spread reads 0.51 to 0.54 px against
a true 0.33 to 0.39 px (see the kept behaviours below), the recommendation
passes PHD2's 1.25" limit, and PHD2 falls back to its default for the
image scale, 0.25 px. With 1 arc-second of seeing every seed falls back,
as PHD2 does: 1.65 times 0.67 px is 1.65".

Run on with 4 px of Dec slack, the assistant's backlash measurement reads
2.89 px, against 2.875 px from PHD2's formula, or 576 ms, and the
assistant recommends 570 ms of compensation, which it can set on the
mount.

## Guide logs from synthetic guiding

The log writer follows the guider's reports and writes what PHD2 writes:
a header for each calibration and each stretch of guiding, the
calibration steps and each axis's result, a row for every guide step and
dropped frame, and notes for dithers and settling. The
`synthetic_guide_log` example calibrates, guides for ten minutes with a
dither and a passing cloud, and writes the log:

```sh
cargo run --example synthetic_guide_log -- synthetic_GuideLog.txt
cargo run --example replay_log -- synthetic_GuideLog.txt
```

The crate's reader takes back the header settings, the calibration steps
and every row. Replayed through the guide algorithms with the settings the
header states, all 296 steps on each axis match the logged corrections to
within 0.0015 px. Over other seeds a step can differ where the log's
three decimal places put an offset exactly on a threshold, the minimum
move or ResistSwitch's fast switch at three times it, as in PHD2's own
logs; the tests allow that and nothing else.

## The setup expert on synthetic mounts

The setup expert runs, in one go, what PHD2 offers as separate tools: its
calibration assistant's advice on where to calibrate, a fresh
calibration graded the way that assistant grades it, then the Guiding
Assistant's sampling and backlash measurement. It applies min-move and
backlash compensation to the profile and the mount, brings the exposure
into the recommended range, and keeps the rest (polar alignment, focus,
a switch to Lowpass2) as advice. Each run goes into the profile's
history.

Over six seeds each, with a 516 mm guide scope and 3.75 um pixels
(1.5"/px), 0.3 to 0.4 arc-seconds of seeing:

| Mount | Calibration | Applied |
|---|---|---|
| Worm gear: 4" of periodic error over 480 s, 6" (4 px) of Dec slack | Good on all six | RA min-move 0.16 to 0.23 px, Dec 0.25 to 0.35 px; backlash compensation 550 to 770 ms |
| Strain wave at 0.5x guide speed: 8" over 120 s, no slack | Poor on all six (orthogonality, rates); the run stops | Nothing |
| The same at 0.9x | Acceptable on four, poor on two | RA min-move 0.17 px; no backlash compensation |
| Encoders: 0.3" of periodic error | Good on all six | Lowpass2 min-move 0.30 to 0.45 px on both axes; exposure kept in PHD2's 4 to 8 s |

The strain-wave result is the expert doing its job: periodic error that
moves the star a twentieth of the guide speed bends the calibration's
legs, and PHD2's grading catches it. A faster guide speed shrinks the
share. Slack of 4 px reads as about 2.9 px by PHD2's backlash formula,
which is why the compensation comes out under the 800 ms the slack takes
at 5 px/s.

The mount-type presets are tomoshibi's starting points, not PHD2's,
except for encoders, where they follow PHD2's wizard and Guiding
Assistant. The measurements replace them.

## The frame pipeline on synthetic frames

A camera's frame goes through the pipeline before the guider sees it, in
PHD2's order: the defect map, or the dark for the exposure; the 2x2
luminance pass for a colour sensor; software binning; noise reduction;
then the frame statistics. Darks and defects apply at the camera's own
binning, so one dark library serves every software binning level.

The tests give the 240-pixel sensor a fixed pattern: a dark-current glow
from one corner, 60 hot pixels (three of them inside the search region
around the guide star, the brightest at 30,000 ADU, well above the star's
peak) and 10 cold pixels. On three seeds each:

| Frames | Result |
|---|---|
| Raw | Guiding never gets going: the star finder sticks to the hot pixel, so calibration sees no movement, or no star is chosen |
| A dark library, 10 darks averaged | Guiding within 0.15 px of a sensor with no pattern |
| A defect map built from the same master dark | Every one of the 70 planted defects found, nothing else; guiding within 0.15 px of a clean sensor |
| A 3x3 median alone | Gets past the isolated hot pixels; within 0.3 px of a clean sensor |
| A 2x2 mean alone | Not enough: a quarter of 30,000 ADU still outshines the star |

Software binning at 2 puts a star at ((x - 0.5) / 2, (y - 0.5) / 2) to
within 0.05 px, and guiding in binned pixels holds the mount as well.
Automatic exposure settles on its target SNR (40, with SNR growing with
the square root of the exposure) within 10%, and goes back to the longest
exposure when the star is lost. With automatic exposure, the mass check
compares mass per unit of exposure, as PHD2's does, so the changing
exposure is not taken for a different star while a cloud still is.

## Whole sessions on a synthetic rig

`tomoshibi-runtime` runs a session one frame at a time: it takes the frame,
runs the pipeline and the guider, sends the pulses, updates the controller,
writes the guide log and sends events, then waits out the exposure delay.
Commands from any thread are applied between frames. A synthetic rig (a
camera, a guide output and a clock over the synthetic mount) runs a
session on simulated time, with faults to inject. On it:

| Session | Result |
|---|---|
| Connect, `guide`, settle, guide, dither, settle | Calibrates, guides within 0.6 px RMS on a drifting mount with periodic error and seeing, and both settles succeed |
| A new session with the saved calibration | Restored on connect with no advisories; guiding starts without calibrating |
| The same after a meridian flip | The calibration is flipped for the west side and saved again; guiding holds |
| The same with a camera of another pixel size | The calibration is dropped, and `guide` calibrates |
| One stalled capture | The camera is disconnected after the 15 s timeout and reconnected; guiding goes on |
| A camera that keeps stalling | Three reconnects in the minute, then capture and guiding stop, as in PHD2 |
| A camera that will not reconnect, or a capture error | Capture and guiding stop; the star is kept, so looping starts again on it |
| Six refused pulses | Each reported; guiding goes on within 0.6 px RMS |
| Refused pulses with `stop_after_pulse_failures` set to 3 | Guiding stops; looping goes on |
| A guide output that hangs | Each pulse fails after its length and 2 s, as PHD2's ASCOM driver does |
| A slewing mount | Guiding stops |
| `stop_capture` while a dither settles | The settle fails as aborted, guiding stops, then capture |
| A full pause | No frames until resumed |
| A dark run and a defect map run | Taken with the shutter closed (or the scope covered); the library and the map go into the pipeline, and guiding uses them |

Drivers that cannot be trusted to give up by themselves can be wrapped so
that each runs on a thread of its own: a capture or pulse that does not
return in time fails with a timeout, and the stuck call is left behind.
Those wrappers are tested with drivers that really hang.

`tomoshibi-server` serves a session over PHD2's event server protocol, on
port 4400 for instance 1. The tests drive it over TCP as a PHD2 client
would: connecting, guiding, dithering and stopping, with the events of a
request sent before its response; the events a second client is sent on
connect; settings, manual pulses, single frames and star images; and
PHD2's errors for bad requests, batches, notifications and overlong
lines. Lock shift is served as PHD2 serves it, since NINA asks for it
each time guiding starts. The methods tomoshibi cannot serve yet (guide
algorithm parameters, coolers, saving images) answer with an error.

## Using it with NINA

`tomoshibi-phd2` is a PHD2 for NINA. Build it with its camera worker:

```sh
cargo build --release -p tomoshibi-phd2 -p tomoshibi-regain
```

and keep `tomoshibi-phd2` and `regain-device` together in one folder. The
worker must come from this build: regain's worker and library speak the
protocol of one regain commit, so the `regain-device` from NINA's Regain
plugin will not do. Copy `crates/tomoshibi-phd2/tomoshibi-phd2.example.toml`
beside the program as `tomoshibi-phd2.toml`, name the camera, and point
`sdk` at a ZWO SDK library (NINA's Regain plugin folder has one) or set
`direct = true`. `tomoshibi-phd2 --list-cameras` prints what regain sees.

In NINA, choose PHD2 as the guider and set its PHD2 path to
`tomoshibi-phd2.exe`. NINA starts it as it starts PHD2, with `-i=N`, and
waits for it to be ready; on Windows the program has no window, so that
NINA's wait for its window to be ready ends at once. NINA then connects
to port 4400 (4400 + N - 1 for instance N), connects the equipment, and
guides, dithers, pauses and stops it as it does PHD2. Shutting the guider
down from NINA ends the program.

### ASCOM and Alpaca equipment

To replace PHD2 without changing equipment, use the drivers PHD2 used.
On Windows a profile can name an ASCOM camera and an ASCOM telescope by
ProgID; `tomoshibi-phd2 --choose camera` (or `telescope`) opens the ASCOM
Chooser and prints the configuration line. On any platform a profile can
name Alpaca devices by address and device number; `tomoshibi-phd2
--discover` lists the Alpaca cameras and telescopes on the network,
including regain-alpaca's mount slots.

```toml
camera = { driver = "ascom", prog_id = "ASCOM.ASICamera2.Camera", gain = 120 }
mount = { driver = "ascom", prog_id = "ASCOM.DeviceHub.Telescope" }
# or
camera = { driver = "alpaca", address = "127.0.0.1:11111", device = 0 }
mount = { driver = "alpaca", address = "127.0.0.1:11111", device = 0 }
```

They behave as PHD2's ASCOM camera and mount do (`tomoshibi-ascom`,
ported from `cam_ascom.cpp` and `scope_ascom.cpp`):

- Each COM driver runs on its own single-threaded apartment thread that
  pumps messages, as ASCOM drivers expect. A call that hangs for a minute
  is given up, so a stuck driver cannot stall the guider.
- The camera takes full frames at binning 1, waits out the exposure, then
  polls `ImageReady` every 20 ms. A frame that has not come
  `exposure + timeout` after starting disconnects the camera, as in PHD2.
  Alpaca images come as ImageBytes, or as JSON from servers without it.
- A pulse is refused while the mount slews. It waits up to a second for a
  running pulse, then sends `PulseGuide` and waits for its whole length and
  for `IsPulseGuiding` to clear. Declination, right ascension, pier side
  and guide rates are read for calibration, as PHD2 reads them.
- NINA and the guider share the mount. A COM local server counts its
  clients, so disconnecting releases only the guider's connection. An
  Alpaca telescope is left connected, because many Alpaca servers would
  disconnect every client.

These have been run against the ASCOM Platform's camera and telescope
simulators over COM, and against ASCOM's OmniSimulator over Alpaca, found
by discovery. They have not been run with real cameras or mounts.

With the stub mount, which accepts guide pulses and moves nothing, a real
camera loops, chooses a star and takes darks, but calibration fails,
because the star never moves. For the whole of guiding, a profile with a
synthetic camera and mount (the default when there is no configuration
file) guides a simulated drifting mount in real time.

The program keeps each profile, with its calibration, as JSON in its state
folder, saved whenever the calibration changes and on exit, and restores
the calibration when the equipment connects, as PHD2 does. It writes a
PHD2 guide log and a debug log to its log folder.

What has been checked: a test starts the program and drives it with
NINA's sequence of calls (connect, guide with calibration, dither, pause,
stop, shut down, then a second run that guides on the restored
calibration), and a .NET program starts it exactly as NINA's
`StartPHD2Process` does and drives regain's simulated camera through the
worker. It has not been run under NINA itself, nor with a real camera.

## Crates

- **`tomoshibi`**: the engine.
- **`tomoshibi-synth`**: synthetic guide frames with known star positions,
  from a seed, and a synthetic mount with virtual time. It contains no PHD2
  code.
- **`tomoshibi-runtime`**: the frame loop, commands, events and fault
  handling, the device traits, the watchdog, and the synthetic rig.
- **`tomoshibi-server`**: the PHD2-compatible event server.
- **`tomoshibi-regain`**: regain cameras as guide cameras, and the
  `regain-device` worker built from the same regain commit.
- **`tomoshibi-ascom`**: ASCOM cameras and telescopes, through COM on
  Windows and Alpaca everywhere, with Alpaca discovery.
- **`tomoshibi-phd2`**: the guider program for NINA and other PHD2
  clients.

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
- The Guiding Assistant's spread of Dec about its fitted line keeps a
  running mean that moves by each change over the whole count, so it
  starts at the first residual and stays near it. A first frame well off
  the line can lift the spread by half and send the min-move
  recommendation to PHD2's default.
- The Guiding Assistant times its Dec drift fit in whole seconds.
- PHD2's statistics never count the change from the first entry to the
  second in an axis's largest jump.
- A guide log header in multi-star mode starts the line after the guider
  summary with a space.
- The calibration assistant judges whether a rate ratio is acceptable by
  its distance from 1, not from the cosine of the declination: the
  expected ratio it compares with is a copy that is never set. It grades a
  calibration with an unknown declination as poor.
- The calibration assistant's suggested declination for a far-north or
  far-south site is truncated to whole degrees.
- Dark subtraction adds the dark's median back as a pedestal. PHD2's
  comment says the dark's median less the light's, but the light's median
  is not yet computed when the dark is subtracted.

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
- The Guiding Assistant takes time from the samples. Its search for the
  calmest two minutes of a long run can loop forever in PHD2 when the data
  has a gap of more than about half a minute; the port moves the window on
  by one entry instead.
- The Guiding Assistant's display, its saved history of past runs, and
  the buttons that apply min-move or switch Dec to Lowpass2 are left to the
  caller; its backlash compensation can be applied.
- PHD2 turns subframes off for the assistant's backlash measurement and
  changes the variable delay; capture is the caller's, so the port leaves
  both to it.
- The guide log's first line names the program that wrote it, not PHD2.
  PHD2 Log Viewer takes no notice of that line.
- PHD2 writes a log header's altitude and azimuth from unset values when
  the site is unknown; the port writes them as unknown.
- The defect map builder keeps every pixel past its threshold. PHD2 keeps
  one of any pixels the same distance from their surroundings, such as
  hot pixels saturated at the same level.
- Software binning at 2 and 4 drops rows and columns that do not fill a
  bin, as PHD2 does at 3; PHD2 reads past the end of such a frame. The
  3x3 median, the defect repair and the defect map builder's filter stop
  at the edges of frames too small for them, where PHD2 reads outside.
- A defect added by hand is placed on the sensor from a star position on
  a processed frame, allowing for software binning and the frame's place
  on the sensor. PHD2 uses the position as it is.
- Darks and defect maps are the caller's to keep; the defect map's text
  format is PHD2's. PHD2's dark library also checks the camera and
  binning it was taken with; the port checks the frame size.
- Exposure and the wait between frames are answers for the caller, who
  takes the frames.
- The calibration assistant slews the mount itself; the port returns the
  slews as a plan for the caller. Its dialog, and the new-profile
  wizard's camera connection and split of hardware and software binning,
  are left to the caller; binning is taken as the combined value.
- PHD2 keeps settings in its equipment profiles; the port has a
  `RigProfile` the caller stores.
- The log writer writes to whatever the caller gives it and takes the
  local time as text. Naming the file, appending to the day's log and
  deleting an empty one are the caller's; `LogSummary::read` and
  `continue_summary` carry the counts on when appending, as PHD2 does.

## Build and test

```sh
cargo test --workspace
cargo test --workspace --features tomoshibi/serde
cargo clippy --workspace --all-targets -- -D warnings
```

`tomoshibi-regain` and `tomoshibi-phd2` fetch regain from GitHub at a
pinned commit. Their tests use regain's simulated camera and open no
hardware.

## Licence

BSD 3-Clause; see `LICENSE`. The ported code remains under the copyright of
PHD2's authors, whose licence texts are in `LICENSES/PHD2.txt`. The
Gaussian-process code PHD2 took from the Max Planck Society is under the
licence in `LICENSES/MPI-IS-GP.txt`. The PHD2 guide logs and data used as
test data are under the licence in `LICENSES/PHD2-MPI-IS-GP.txt`.
`NOTICE.md` lists each ported file with its source and copyright holders.
`tomoshibi-regain` and `tomoshibi-phd2` use PulsarFab regain, under the
Apache License 2.0 in `LICENSES/regain-Apache-2.0.txt`.
