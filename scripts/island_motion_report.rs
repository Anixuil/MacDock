//! Summarize one explicitly selected set of synthetic animation samples.
//! Compile separately with rustc --edition 2021 scripts/island_motion_report.rs.
//! Pipe the selected records to island_motion_report --synthetic 120.
//! No default input path, configuration lookup, or access to the application.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct Samples {
    sessions: BTreeSet<usize>,
    micros: Vec<usize>,
}

fn report(input: &str, hz: f64) -> Result<String, &'static str> {
    if !hz.is_finite() || !(20.0..=1000.).contains(&hz) {
        return Err("Expected a fixed display refresh rate in Hz.");
    }
    if input.len() > MAX_BYTES {
        return Err("Choose a single synthetic run no larger than 2 MiB.");
    }
    let mut samples = BTreeMap::<&str, Samples>::new();
    for line in input.lines().filter(|line| !line.trim().is_empty()) {
        let mut words = line.split_ascii_whitespace();
        let (Some(session), Some(phase), Some(value), None) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            return Err("Incomplete frame sample.");
        };
        if matches!(phase, "frame_stats_dropped" | "frame_stats_truncated")
            || phase.ends_with("_input_overflow")
            || phase.ends_with("_input_unmatched")
        {
            return Err("Incomplete sampling or unmatched input. Repeat this synthetic run.");
        }
        let session = session.parse::<usize>().map_err(|_| "Invalid session number.")?;
        let micros = value
            .strip_suffix("us")
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or("Missing microsecond duration.")?;
        if !phase.starts_with("island_") {
            continue;
        }
        if phase.len() > 64
            || !phase
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        {
            return Err("Unexpected phase label.");
        }
        let set = samples.entry(phase).or_default();
        if session != 0 && !set.sessions.insert(session) && phase.ends_with("_first_submit") {
            return Err("Duplicate first frame. Do not merge separate runs.");
        }
        set.micros.push(micros);
    }
    if samples.is_empty() {
        return Err("No island samples in the selected input.");
    }
    let mut out = format!(
        "Synthetic submissions at {hz} Hz, frame budget {:.3} ms\n",
        1000. / hz
    );
    for (phase, mut set) in samples {
        let values = &mut set.micros;
        let n = values.len();
        let _ = write!(out, "{phase}   n={n}   sessions={}", set.sessions.len());
        if ["_submit_failed", "_input_coalesced", "_input_cancelled"]
            .iter()
            .any(|suffix| phase.ends_with(suffix))
        {
            out.push('\n');
            continue;
        }
        values.sort_unstable();
        let ms = |percent: usize| values[(percent * n).div_ceil(100) - 1] as f64 / 1000.;
        let _ = write!(
            out,
            "   p50={:.3}   p95={:.3}   p99={:.3}   max={:.3} ms",
            ms(50),
            ms(95),
            ms(99),
            ms(100)
        );
        if phase.ends_with("_submit_gap") {
            let over = values.iter().filter(|&&us| us as f64 * hz > 1_500_000.).count();
            let _ = write!(out, "   >1.5T={over}/{n} ({:.2}%)", 100. * over as f64 / n as f64);
        }
        out.push('\n');
    }
    Ok(out)
}

#[cfg(not(test))]
fn main() -> Result<(), &'static str> {
    use std::io::{IsTerminal, Read};
    let mut arguments = std::env::args().skip(1);
    let hz = match (arguments.next().as_deref(), arguments.next(), arguments.next()) {
        (Some("--synthetic"), Some(hz), None) => hz.parse::<f64>().map_err(|_| "Invalid refresh rate.")?,
        _ => {
            return Err(
                "Usage: island_motion_report --synthetic <Hz> with selected synthetic samples on stdin.",
            )
        }
    };
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err("Pipe a synthetic run to stdin.");
    }
    let mut input = String::new();
    stdin
        .lock()
        .take(MAX_BYTES as u64 + 1)
        .read_to_string(&mut input)
        .map_err(|_| "Cannot read the selected synthetic samples.")?;
    print!("{}", report(&input, hz)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_and_delayed_submits_are_split_by_lane() {
        let mut input =
            "0 dock_work 800us\n6 island_shared_input_cancelled 0us\n5 island_panel_first_submit 1200us\n"
                .to_owned();
        for us in 1..=100 {
            let _ = writeln!(input, "5 island_panel_submit_gap {}us", us * 200);
        }
        let out = report(&input, 100.).unwrap();
        assert!(!out.contains("dock_work"));
        assert!(out.contains("p50=10.000   p95=19.000   p99=19.800   max=20.000 ms"));
        assert!(out.contains(">1.5T=25/100 (25.00%)"));
        assert!(out.contains("island_shared_input_cancelled   n=1   sessions=1\n"));
    }

    #[test]
    fn incomplete_or_overlapping_runs_cannot_produce_percentiles() {
        let good = "1 island_strip_first_submit 150us\n";
        for bad in [
            "0 frame_stats_dropped 0us",
            "0 frame_stats_truncated 0us",
            "0 island_strip_input_overflow 0us",
            "0 island_strip_input_unmatched 0us",
            "2 island_strip_submit_gap",
            good,
        ] {
            assert!(report(&format!("{good}{bad}"), 120.).is_err());
        }
        assert!(report("", 60.).is_err());
        assert!(report(good, f64::NAN).is_err());
    }
}
