//! Times as the player and the trim tool show them.

/// `1:05.4`, to a tenth of a second, for trimming.
#[cfg(target_os = "macos")]
pub fn clock_tenths(seconds: f64) -> String {
    let tenths = (seconds.max(0.) * 10.).round();
    format!("{}.{}", clock(tenths / 10.), tenths as u64 % 10)
}

/// `1:05`, or `1:02:05` past an hour.
pub fn clock(seconds: f64) -> String {
    let whole = seconds.max(0.) as u64;
    let (hours, minutes, seconds) = (whole / 3600, whole / 60 % 60, whole % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_reads_as_a_player_shows_it() {
        assert_eq!(clock(0.), "0:00");
        assert_eq!(clock(65.4), "1:05");
        assert_eq!(clock(3725.), "1:02:05");
        assert_eq!(clock(-1.), "0:00");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_trim_clock_reads_to_the_tenth() {
        assert_eq!(clock_tenths(65.44), "1:05.4");
        // Rounding up carries into the seconds.
        assert_eq!(clock_tenths(59.96), "1:00.0");
    }
}
