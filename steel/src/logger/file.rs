use std::{
    fs::{self, File, OpenOptions},
    io::{Result, Write},
    path::{Path, PathBuf},
};

use jiff::{
    SignedDuration, Timestamp,
    civil::DateTime,
    tz::{Offset, TimeZone},
};

use crate::config::RotationTimeFormat;

const SECONDS_PER_HOUR: i64 = 60 * 60;
const SECONDS_PER_DAY: i64 = 24 * SECONDS_PER_HOUR;
const WEEK: SignedDuration = SignedDuration::from_hours(7 * 24);

pub struct LogFile {
    file: Option<File>,
    date: Timestamp,
    base_path: PathBuf,
    rotation_time: RotationTimeFormat,
}
impl LogFile {
    pub fn new(
        base_path: PathBuf,
        rotation_time: RotationTimeFormat,
        enabled: bool,
    ) -> Result<Self> {
        let date = Timestamp::now();

        let file = if enabled {
            Self::archive_existing_latest(&base_path)?;
            Some(Self::open_latest(&base_path)?)
        } else {
            None
        };
        Ok(Self {
            file,
            date,
            base_path,
            rotation_time,
        })
    }

    fn latest_filename(base_path: &Path) -> PathBuf {
        base_path.join("latest.log")
    }

    fn open_latest(base_path: &Path) -> Result<File> {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(Self::latest_filename(base_path))
    }

    fn archive_filename(base_path: &Path, date: DateTime) -> PathBuf {
        let base_name = date.strftime("%Y-%m-%d-%H%M%S");
        let mut path = base_path.join(format!("{base_name}.log"));
        let mut suffix = 1;
        while path.exists() {
            path = base_path.join(format!("{base_name}-{suffix}.log"));
            suffix += 1;
        }
        path
    }

    fn archive_existing_latest(base_path: &Path) -> Result<()> {
        let latest = Self::latest_filename(base_path);
        let Ok(metadata) = fs::metadata(&latest) else {
            return Ok(());
        };
        if metadata.len() == 0 {
            return Ok(());
        }

        let modified = Timestamp::try_from(metadata.modified()?).map_err(std::io::Error::other)?;
        let archive = Self::archive_filename(base_path, TimeZone::system().to_datetime(modified));
        fs::rename(latest, archive)
    }

    fn rotate_latest(&mut self, now: Timestamp) -> Result<()> {
        if let Some(mut file) = self.file.take() {
            file.flush()?;
        }

        let latest = Self::latest_filename(&self.base_path);
        if fs::metadata(&latest).is_ok_and(|metadata| metadata.len() > 0) {
            let archive =
                Self::archive_filename(&self.base_path, TimeZone::system().to_datetime(now));
            fs::rename(latest, archive)?;
        }

        self.date = now;
        self.file = Some(Self::open_latest(&self.base_path)?);
        Ok(())
    }

    fn check_time(&self, now: Timestamp) -> bool {
        match self.rotation_time {
            RotationTimeFormat::None => false,
            RotationTimeFormat::Hourly => {
                Self::utc_period(now, SECONDS_PER_HOUR)
                    != Self::utc_period(self.date, SECONDS_PER_HOUR)
            }
            RotationTimeFormat::Daily => {
                Self::utc_period(now, SECONDS_PER_DAY)
                    != Self::utc_period(self.date, SECONDS_PER_DAY)
            }
            RotationTimeFormat::Weekly => now.duration_since(self.date) >= WEEK,
            RotationTimeFormat::Monthly => {
                let previous = Offset::UTC.to_datetime(self.date);
                let current = Offset::UTC.to_datetime(now);
                previous.year() != current.year() || previous.month() != current.month()
            }
        }
    }

    fn utc_period(time: Timestamp, seconds_per_period: i64) -> i64 {
        let whole_seconds = time.as_second() - i64::from(time.subsec_nanosecond() < 0);
        whole_seconds.div_euclid(seconds_per_period)
    }

    pub fn disable(&mut self) {
        self.file = None;
    }
}

impl Write for LogFile {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        if self.rotation_time != RotationTimeFormat::None {
            let now = Timestamp::now();
            if self.check_time(now) {
                self.rotate_latest(now)?;
            }
        }

        let Some(file) = self.file.as_mut() else {
            return Ok(buf.len());
        };
        file.write(buf)
    }

    fn flush(&mut self) -> Result<()> {
        let Some(ref mut file) = self.file else {
            return Ok(());
        };
        file.flush()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env, process,
        result::Result as StdResult,
        time::{SystemTime, UNIX_EPOCH},
    };

    use jiff::civil::date;

    use super::*;

    fn test_log_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time should be after unix epoch")
            .as_nanos();
        env::temp_dir().join(format!(
            "steel-log-file-test-{name}-{}-{nanos}",
            process::id()
        ))
    }

    #[test]
    fn weekly_rotation_uses_elapsed_time_without_day_underflow() {
        let date = "2026-01-31T00:00:00Z".parse().expect("valid timestamp");
        let log_file = LogFile {
            file: None,
            date,
            base_path: PathBuf::new(),
            rotation_time: RotationTimeFormat::Weekly,
        };

        let next_day = "2026-02-01T00:00:00Z".parse().expect("valid timestamp");
        let next_week = "2026-02-07T00:00:00Z".parse().expect("valid timestamp");

        assert!(!log_file.check_time(next_day));
        assert!(log_file.check_time(next_week));
    }

    #[test]
    fn archive_filename_uses_collision_suffixes() {
        let path = test_log_dir("collision");
        fs::create_dir_all(&path).expect("test dir should be created");

        let date = date(2026, 6, 18).at(14, 22, 3, 0);
        fs::write(path.join("2026-06-18-142203.log"), "first")
            .expect("archive placeholder should be written");
        fs::write(path.join("2026-06-18-142203-1.log"), "second")
            .expect("archive placeholder should be written");

        let archive = LogFile::archive_filename(&path, date);

        assert_eq!(
            archive.file_name().and_then(|name| name.to_str()),
            Some("2026-06-18-142203-2.log")
        );
        fs::remove_dir_all(path).expect("test dir should be removed");
    }

    #[test]
    fn startup_archives_existing_non_empty_latest() {
        let path = test_log_dir("startup");
        fs::create_dir_all(&path).expect("test dir should be created");
        let latest = path.join("latest.log");
        fs::write(&latest, "previous run").expect("latest should be written");

        LogFile::new(path.clone(), RotationTimeFormat::Daily, true).expect("log file should open");

        assert!(latest.exists());
        assert_eq!(
            fs::read_to_string(&latest).expect("latest should be readable"),
            ""
        );
        let archives = fs::read_dir(&path)
            .expect("test dir should be readable")
            .filter_map(StdResult::ok)
            .filter(|entry| entry.file_name() != "latest.log")
            .collect::<Vec<_>>();
        assert_eq!(archives.len(), 1);
        assert_eq!(
            fs::read_to_string(archives[0].path()).expect("archive should be readable"),
            "previous run"
        );

        fs::remove_dir_all(path).expect("test dir should be removed");
    }
}
