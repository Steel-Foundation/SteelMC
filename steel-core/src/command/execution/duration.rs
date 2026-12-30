use chrono::{DateTime, Utc};
use text_components::TextComponent;

use steel_utils::translations;

use crate::command::brigadier::{
    CommandSyntaxError, CommandSyntaxErrorKind, StringReader, SuggestionsBuilder,
};

const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_HOUR: i64 = 60 * SECONDS_PER_MINUTE;
const SECONDS_PER_DAY: i64 = 24 * SECONDS_PER_HOUR;
const SECONDS_PER_WEEK: i64 = 7 * SECONDS_PER_DAY;
/// Calendar months are approximated as 30 days.
const SECONDS_PER_MONTH: i64 = 30 * SECONDS_PER_DAY;
/// Leap years are ignored.
const SECONDS_PER_YEAR: i64 = 365 * SECONDS_PER_DAY;

pub fn parse_duration(reader: &mut StringReader<'_>) -> Result<DateTime<Utc>, CommandSyntaxError> {
    let value = reader.read_int()?;
    if value < 0 {
        return Err(reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(
            TextComponent::plain("The duration cannot be negative"),
        ))));
    }
    let unit = reader.read_unquoted_string();
    let seconds_per_unit: i64 = match unit {
        "s" => 1,
        "min" => SECONDS_PER_MINUTE,
        "h" => SECONDS_PER_HOUR,
        "d" => SECONDS_PER_DAY,
        "w" => SECONDS_PER_WEEK,
        "mo" => SECONDS_PER_MONTH,
        "y" => SECONDS_PER_YEAR,
        _ => {
            return Err(reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(
                TextComponent::from(&translations::ARGUMENT_TIME_INVALID_UNIT),
            ))));
        }
    };
    let now = Utc::now();
    let total_seconds = i64::from(value) * seconds_per_unit;
    let target_ts = now.timestamp().saturating_add(total_seconds);

    DateTime::from_timestamp(target_ts, now.timestamp_subsec_nanos()).ok_or_else(|| {
        reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(
            TextComponent::plain("Duration overflow"),
        )))
    })
}

pub fn suggest_duration_units(builder: &mut SuggestionsBuilder<'_>) {
    let mut reader = StringReader::new(builder.remaining());
    if reader.read_float().is_err() {
        return;
    }
    let number = reader.read_so_far();
    let unit = reader.read_unquoted_string();
    for candidate in ["s", "min", "h", "d", "w", "mo", "y"] {
        if candidate.starts_with(unit) {
            builder.suggest(format!("{number}{candidate}"));
        }
    }
}
