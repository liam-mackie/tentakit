use crate::tool::*;
use crate::tools::timefmt;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};

pub struct TimeConvert;

impl Tool for TimeConvert {
    fn id(&self) -> &'static str {
        "time.convert"
    }
    fn name(&self) -> &'static str {
        "Timestamp Converter"
    }
    fn category(&self) -> Category {
        Category::Text
    }
    fn description(&self) -> &'static str {
        "Convert between unix timestamps and human-readable dates."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["time", "epoch", "unix", "timestamp", "date", "iso", "8601", "convert"]
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![ParamSpec::choice("unit", "Unit", vec!["auto", "s", "ms"], "auto")]
    }
    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError> {
        let text = input.as_str().trim();
        let unit = params.get_or("unit", "auto");

        if text.is_empty() || text.eq_ignore_ascii_case("now") {
            let dt = Utc::now();
            return Ok(Output::mono(iso(dt))
                .with_sections(vec![human_section(dt), unix_section(dt)]));
        }

        if text.bytes().all(|b| b.is_ascii_digit()) {
            let dt = from_unix(text, unit)?;
            return Ok(Output::mono(iso(dt)).with_sections(vec![human_section(dt)]));
        }

        let dt = from_date(text)?;
        Ok(Output::mono(dt.timestamp().to_string()).with_sections(vec![unix_section(dt)]))
    }
}

fn iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn human_section(dt: DateTime<Utc>) -> Section {
    Section::new(
        "Human Time",
        vec![
            Row::new("ISO 8601 (UTC)", iso(dt)),
            Row::new("Local time", dt.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S %Z").to_string()),
            Row::new("Relative", timefmt::relative(dt)),
        ],
    )
}

fn unix_section(dt: DateTime<Utc>) -> Section {
    Section::new(
        "Unix Time",
        vec![
            Row::new("Seconds", dt.timestamp().to_string()),
            Row::new("Milliseconds", dt.timestamp_millis().to_string()),
        ],
    )
}

fn from_unix(digits: &str, unit: &str) -> Result<DateTime<Utc>, ToolError> {
    let n: i64 =
        digits.parse().map_err(|_| ToolError::Invalid("timestamp is out of range".into()))?;
    // auto: 13-digit values are milliseconds, 10-digit are seconds.
    let millis = match unit {
        "s" => false,
        "ms" => true,
        _ => digits.len() >= 12,
    };
    let dt = if millis {
        DateTime::from_timestamp_millis(n)
    } else {
        DateTime::from_timestamp(n, 0)
    };
    dt.ok_or_else(|| ToolError::Invalid("timestamp is out of range".into()))
}

fn from_date(s: &str) -> Result<DateTime<Utc>, ToolError> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        return Ok(Utc.from_utc_datetime(&naive));
    }
    if let Ok(date) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0).unwrap()));
    }
    if let Some(dt) = timefmt::parse_human(s) {
        return Ok(dt);
    }
    Err(ToolError::Invalid("not a unix timestamp or a recognised date".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, unit: &str) -> Result<Output, ToolError> {
        TimeConvert.run(&Input::text(text), &Params::new().with("unit", unit))
    }

    #[test]
    fn unix_seconds_to_iso() {
        let out = run("1516239022", "auto").unwrap();
        assert_eq!(out.body, "2018-01-18T01:30:22Z");
        assert_eq!(out.sections[0].title, "Human Time");
        assert_eq!(out.sections[0].rows[0].value, "2018-01-18T01:30:22Z");
    }

    #[test]
    fn auto_detects_milliseconds() {
        let out = run("1516239022000", "auto").unwrap();
        assert_eq!(out.body, "2018-01-18T01:30:22Z");
    }

    #[test]
    fn unit_override_forces_seconds() {
        // 13 digits but told they're seconds → far-future date, not ms.
        let out = run("1516239022000", "s").unwrap();
        assert_ne!(out.body, "2018-01-18T01:30:22Z");
    }

    #[test]
    fn date_string_to_unix() {
        let out = run("2018-01-18", "auto").unwrap();
        assert_eq!(out.body, "1516233600");
        assert_eq!(out.sections[0].title, "Unix Time");
        assert_eq!(out.sections[0].rows[0].value, "1516233600");
        assert_eq!(out.sections[0].rows[1].value, "1516233600000");
    }

    #[test]
    fn rfc3339_to_unix() {
        let out = run("2018-01-18T01:30:22Z", "auto").unwrap();
        assert_eq!(out.body, "1516239022");
    }

    #[test]
    fn now_reports_both_directions() {
        let out = TimeConvert.run(&Input::Empty, &Params::new()).unwrap();
        assert_eq!(out.sections.len(), 2);
        assert_eq!(out.sections[0].title, "Human Time");
        assert_eq!(out.sections[1].title, "Unix Time");
    }

    #[test]
    fn rejects_gibberish() {
        assert!(run("not a date", "auto").is_err());
    }

    #[test]
    fn human_datetime_to_unix() {
        // "Jul 6, 2026 4:07 PM" is 2026-07-06T16:07:00Z.
        let out = run("Jul 6, 2026 4:07 PM", "auto").unwrap();
        assert_eq!(out.body, "1783354020");
    }

    #[test]
    fn full_month_name_date_only() {
        // %B parses the long name too, so "July" behaves like "Jul".
        let out = run("July 6, 2026", "auto").unwrap();
        assert_eq!(out.body, "1783296000");
    }

    #[test]
    fn rfc2822_offset_is_honoured() {
        // 12:07 at -0400 is 16:07 UTC — the offset must be applied, not dropped.
        let out = run("6 Jul 2026 12:07:00 -0400", "auto").unwrap();
        assert_eq!(out.body, "1783354020");
    }

    #[test]
    fn slash_date_to_unix() {
        // Month-first US slash date, midnight UTC.
        let out = run("07/06/2026", "auto").unwrap();
        assert_eq!(out.body, "1783296000");
    }

    #[test]
    fn lowercase_month_parses() {
        // chrono matches month names case-insensitively, so "jul" is accepted.
        let out = run("jul 6, 2026", "auto").unwrap();
        assert_eq!(out.body, "1783296000");
    }
}
