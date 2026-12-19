// Original work for tomoshibi. Copyright (c) 2026 the tomoshibi
// contributors. Distributed under the BSD 3-Clause licence.

//! The regain camera worker, built from the same regain commit as the
//! adapter so that the two speak the same protocol. regain-core starts it
//! as `regain-device VENDOR camera-sdk|camera-direct`; it runs one camera
//! in its own process.

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let vendor = args.next().unwrap_or_default();
    if vendor == "--version" {
        println!(
            "regain-device for tomoshibi {} (regain 22344884)",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    let device = args.next().unwrap_or_default();
    let args: Vec<String> = args.collect();
    match (vendor.as_str(), device.as_str()) {
        ("zwo", "camera-sdk") => regain_zwo::asi::sdk::run(args),
        ("zwo", "camera-direct") => regain_zwo::asi::direct::run(args),
        ("qhy", "camera-sdk") => regain_qhy::sdk::run(args),
        // regain builds the SDK-free QHY backend only on Windows.
        #[cfg(windows)]
        ("qhy", "camera-direct") => regain_qhy::direct::run(args),
        _ => anyhow::bail!("Usage: regain-device zwo|qhy camera-sdk|camera-direct [arguments]"),
    }
}
