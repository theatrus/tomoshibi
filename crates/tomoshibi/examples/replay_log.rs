//! Replays PHD2 guide logs through tomoshibi's guide algorithms and
//! reports how the corrections compare with the logged ones.
//!
//! ```sh
//! cargo run --example replay_log -- PHD2_GuideLog_2026-01-02_200000.txt
//! ```

use std::process::ExitCode;

use tomoshibi::guide_log::{Axis, GuideLog, replay};

fn main() -> ExitCode {
    let paths: Vec<String> = std::env::args().skip(1).collect();
    if paths.is_empty() {
        eprintln!("usage: replay_log <guide log>...");
        return ExitCode::FAILURE;
    }

    for path in &paths {
        let text = match std::fs::read(path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) => {
                eprintln!("{path}: {e}");
                return ExitCode::FAILURE;
            }
        };
        let log = GuideLog::parse(&text);
        println!("{path}: {} guiding sessions", log.sessions.len());

        for session in &log.sessions {
            println!("  session {}", session.started);
            for (axis, settings) in [
                (Axis::Ra, &session.settings.x_algorithm),
                (Axis::Dec, &session.settings.y_algorithm),
            ] {
                match replay(session, axis) {
                    Ok(points) => {
                        let within = points
                            .iter()
                            .filter(|p| p.difference().abs() <= 0.0015)
                            .count();
                        let worst = points
                            .iter()
                            .map(|p| p.difference().abs())
                            .fold(0.0, f64::max);
                        println!(
                            "    {axis:?}: {within} of {} steps within 0.0015 px, \
                             worst {worst:.3} px, {settings:?}",
                            points.len()
                        );
                        for p in points
                            .iter()
                            .filter(|p| p.difference().abs() > 0.0015)
                            .take(10)
                        {
                            println!(
                                "      frame {}: raw {:.3}, logged {:.3}, replayed {:.3}",
                                p.frame, p.raw, p.logged, p.replayed
                            );
                        }
                    }
                    Err(e) => println!("    {axis:?}: not replayed, {e:?}"),
                }
            }
        }
    }

    ExitCode::SUCCESS
}
