use chrono::{Duration, Local, NaiveDateTime, Timelike};
use std::path::Path;

use crate::config::Config;
use crate::datafile;
use crate::format;
use crate::interval::Interval;
use crate::parse::{parse_energy_and_desc, parse_start_args, truncate_to_minutes};
use crate::state;

pub fn run(
    config: &Config,
    preset: Option<&str>,
    duration_str: &str,
    cont: bool,
    args: &[String],
) -> Result<(), String> {
    let data_dir = config.data_dir()?;
    let _operation_lock = datafile::lock_data_dir(&data_dir)?;
    let now = Local::now().naive_local();
    let date = now.date();
    let now_time = truncate_to_minutes(now.time());

    let duration = parse_duration(duration_str)?;

    // Calculate start_time = now - duration (using minute arithmetic to detect underflow)
    let now_minutes = now_time.hour() as i64 * 60 + now_time.minute() as i64;
    let start_minutes = now_minutes - duration.num_minutes();
    if start_minutes < 0 {
        return Err("injection would cross midnight — use 'teum add' instead".into());
    }
    let start_time = chrono::NaiveTime::from_hms_opt(
        (start_minutes / 60) as u32,
        (start_minutes % 60) as u32,
        0,
    )
    .unwrap();

    let end_time = if cont { None } else { Some(now_time) };

    // Resolve project, tags, energy, description
    let (project, tags, energy, description) = if let Some(preset_name) = preset {
        let p = config.resolve_preset(preset_name)?;
        let (energy, desc) = parse_energy_and_desc(args)?;
        (p.project.clone(), p.tags.clone(), energy, desc)
    } else {
        parse_start_args(args)?
    };

    trim_previous(
        &data_dir,
        date.and_time(start_time),
        date.and_time(now_time),
    )?;

    let interval = Interval {
        date,
        start: start_time,
        end: end_time,
        project,
        tags,
        energy,
        description,
    };

    let path = datafile::week_filepath(&data_dir, date);
    datafile::append_interval(&path, &interval)?;
    // With --continue the injected entry is now the running timer; otherwise
    // any prior timer was trimmed closed and nothing is running.
    state::warn_on_err(state::write(
        config,
        if cont { Some(&interval) } else { None },
        None,
    ));

    // Display
    let mut meta = format!("@{}", interval.project);
    for tag in &interval.tags {
        meta.push_str(&format!(" #{tag}"));
    }

    if cont {
        println!("Injected: {meta}");
        if !interval.description.is_empty() {
            println!("          {}", interval.description);
        }
        println!("Running:  {} -", start_time.format("%H:%M"));
    } else {
        let dur = interval
            .duration()
            .ok_or("internal error: injected interval has no duration")?;
        println!("Injected: {meta}");
        if !interval.description.is_empty() {
            println!("          {}", interval.description);
        }
        println!(
            "{} - {} ({})",
            start_time.format("%H:%M"),
            now_time.format("%H:%M"),
            format::duration_str(dur)
        );
    }

    Ok(())
}

fn trim_previous(data_dir: &Path, from: NaiveDateTime, to: NaiveDateTime) -> Result<(), String> {
    let mut target = None;
    for path in datafile::week_filepaths(data_dir)? {
        for iv in datafile::read_intervals(&path)? {
            let start = iv.date.and_time(iv.start);
            if let Some(duration) = iv.duration() {
                let end = start + duration;
                if end <= from || start >= to || end == start {
                    continue;
                }
                if end > to {
                    return Err(
                        "inject would remove time after the injection; use 'teum edit'".into(),
                    );
                }
            }
            super::validate_close_time(&iv, from.date(), from.time())?;
            if target.is_some() {
                return Err("inject overlaps multiple entries; use 'teum edit'".into());
            }
            target = Some((path.clone(), iv));
        }
    }
    if let Some((path, iv)) = target {
        datafile::trim_interval(&path, &iv, from.time())?;
        eprintln!("(trimmed previous entry to {})", from.format("%H:%M"));
    }
    Ok(())
}

fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim().to_lowercase();
    let (hours, minutes) = if let Some((hours, rest)) = s.split_once('h') {
        let hours: i64 = hours
            .parse()
            .map_err(|_| format!("invalid duration '{s}'"))?;
        let minutes = if rest.is_empty() {
            0
        } else {
            let minutes = rest
                .strip_suffix('m')
                .ok_or_else(|| format!("invalid duration '{s}' — expected format like 1h30m"))?;
            minutes
                .parse()
                .map_err(|_| format!("invalid duration '{s}'"))?
        };
        (hours, minutes)
    } else {
        let minutes = s
            .strip_suffix('m')
            .ok_or_else(|| format!("invalid duration '{s}' — use format like 30m or 1h30m"))?;
        let minutes = minutes
            .parse()
            .map_err(|_| format!("invalid duration '{s}'"))?;
        (0, minutes)
    };

    let total = hours
        .checked_mul(60)
        .and_then(|hours| hours.checked_add(minutes))
        .ok_or("duration is too large")?;
    if total <= 0 {
        return Err("duration must be positive".into());
    }

    Ok(Duration::minutes(total))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trim(dir: &Path) -> Result<(), String> {
        let from = "2026-12-14T00:15:00".parse::<NaiveDateTime>().unwrap();
        trim_previous(dir, from, from + Duration::minutes(15))
    }

    #[test]
    fn ignores_yesterdays_clock_time_and_trims_the_exact_overnight_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2026-w50.txt");
        let day = "2026-12-13 10:00 - 18:00 | @focus | earlier";
        std::fs::write(&path, day).unwrap();
        trim(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), day);

        let night = "2026-12-13 23:45 - 00:20 | @focus | overnight";
        std::fs::write(&path, format!("{night}\n# backfill\n{day}")).unwrap();
        trim(dir.path()).unwrap();
        let edited = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            edited,
            format!("2026-12-13 23:45 - 00:15 | @focus | overnight\n# backfill\n{day}")
        );
    }

    #[test]
    fn refuses_ambiguous_or_destructive_trims_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2026-w51.txt");
        for text in [
            "2026-12-14 00:01 - 00:20 | @one |\n2026-12-14 00:03 - 00:21 | @two |",
            "2026-12-14 00:01 - 00:20 | @one |\n2026-12-14 00:03 - | @two |",
            "2026-12-14 00:16 - 00:21 | @one |",
            "2026-12-14 00:01 - 00:40 | @one |",
        ] {
            std::fs::write(&path, text).unwrap();
            assert!(trim(dir.path()).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn parse_minutes() {
        assert_eq!(parse_duration("30m").unwrap(), Duration::minutes(30));
        assert_eq!(parse_duration("90m").unwrap(), Duration::minutes(90));
    }

    #[test]
    fn parse_hours() {
        assert_eq!(parse_duration("1h").unwrap(), Duration::minutes(60));
        assert_eq!(parse_duration("2h").unwrap(), Duration::minutes(120));
    }

    #[test]
    fn parse_hours_and_minutes() {
        assert_eq!(parse_duration("1h30m").unwrap(), Duration::minutes(90));
        assert_eq!(parse_duration("2h15m").unwrap(), Duration::minutes(135));
    }

    #[test]
    fn reject_invalid_durations() {
        assert!(parse_duration("").is_err());
        assert!(parse_duration("abc").is_err());
        assert!(parse_duration("0m").is_err());
        assert!(parse_duration("h30m").is_err());
        assert!(parse_duration("30mjunk").is_err());
        assert!(parse_duration("1h30mgarbage").is_err());
    }
}
