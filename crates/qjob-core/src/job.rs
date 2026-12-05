//! Job identifiers, statuses and failure reasons.

use std::fmt::{self, Write as _};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Error returned when text is not a valid job ID, status, failure reason or reservation mode.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {kind}: {value:?}")]
pub struct ParseError {
    kind: &'static str,
    value: String,
}

impl ParseError {
    pub(crate) fn new(kind: &'static str, value: &str) -> Self {
        Self {
            kind,
            value: value.to_owned(),
        }
    }
}

/// Job identifier: 12 lowercase hexadecimal digits.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(String);

impl JobId {
    /// Generates a random ID from 6 bytes of OS randomness.
    ///
    /// # Panics
    ///
    /// Panics if the operating system cannot provide random bytes.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 6];
        getrandom::fill(&mut bytes).expect("OS randomness is unavailable");
        let mut id = String::with_capacity(12);
        for byte in bytes {
            write!(id, "{byte:02x}").expect("writing to a String cannot fail");
        }
        Self(id)
    }

    /// The ID as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for JobId {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let valid = s.len() == 12 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if valid {
            Ok(Self(s.to_owned()))
        } else {
            Err(ParseError::new("job id", s))
        }
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for JobId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for JobId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// Lifecycle state of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    /// Waiting for resources.
    Queued,
    /// Executing.
    Running,
    /// Cancellation requested; the process is being stopped.
    Cancelling,
    /// Finished successfully.
    Done,
    /// Finished unsuccessfully.
    Failed,
    /// Cancelled before or during execution.
    Cancelled,
}

impl JobStatus {
    /// The lowercase name used in the database and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Cancelling => "cancelling",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether the job has finished for good (done, failed or cancelled).
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }

    /// Whether the job currently holds resources (running or cancelling).
    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Cancelling)
    }
}

impl FromStr for JobStatus {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "cancelling" => Ok(Self::Cancelling),
            "done" => Ok(Self::Done),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(ParseError::new("job status", s)),
        }
    }
}

/// Why a job ended in the failed state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FailReason {
    /// Exceeded its walltime.
    Walltime,
    /// Killed by the out-of-memory killer.
    Oom,
    /// The process could not be started.
    Spawn,
    /// Stopped by an external SIGTERM, such as a host shutdown.
    Terminated,
    /// The monitor process vanished without leaving a result.
    Lost,
}

impl FailReason {
    /// The lowercase name used in the database and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Walltime => "walltime",
            Self::Oom => "oom",
            Self::Spawn => "spawn",
            Self::Terminated => "terminated",
            Self::Lost => "lost",
        }
    }
}

impl FromStr for FailReason {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "walltime" => Ok(Self::Walltime),
            "oom" => Ok(Self::Oom),
            "spawn" => Ok(Self::Spawn),
            "terminated" => Ok(Self::Terminated),
            "lost" => Ok(Self::Lost),
            _ => Err(ParseError::new("fail reason", s)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod job_id {
        use super::*;

        #[test]
        fn is_twelve_hex_digits() {
            let id = JobId::generate();
            assert_eq!(id.as_str().len(), 12);
            assert!(
                id.as_str()
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
            assert!("XYZ".parse::<JobId>().is_err());
        }

        #[test]
        fn ids_are_unique() {
            assert_ne!(JobId::generate(), JobId::generate());
        }

        #[test]
        fn parse_rejects_malformed() {
            assert!("0123456789ab".parse::<JobId>().is_ok());
            for bad in [
                "",
                "0123456789a",
                "0123456789abc",
                "0123456789AB",
                "0123456789ag",
            ] {
                assert!(bad.parse::<JobId>().is_err(), "{bad}");
            }
        }

        #[test]
        fn serde_is_a_plain_string_and_validates() {
            let id: JobId = "0123456789ab".parse().unwrap();
            assert_eq!(serde_json::to_string(&id).unwrap(), "\"0123456789ab\"");
            assert_eq!(id.to_string(), "0123456789ab");
            assert_eq!(
                serde_json::from_str::<JobId>("\"0123456789ab\"").unwrap(),
                id
            );
            assert!(serde_json::from_str::<JobId>("\"NOPE\"").is_err());
        }
    }

    mod job_status {
        use super::*;

        const ALL: [JobStatus; 6] = [
            JobStatus::Queued,
            JobStatus::Running,
            JobStatus::Cancelling,
            JobStatus::Done,
            JobStatus::Failed,
            JobStatus::Cancelled,
        ];

        #[test]
        fn literal_values() {
            assert_eq!(JobStatus::Queued.as_str(), "queued");
            assert_eq!(JobStatus::Running.as_str(), "running");
            assert_eq!(JobStatus::Done.as_str(), "done");
            assert_eq!(JobStatus::Failed.as_str(), "failed");
            assert_eq!(JobStatus::Cancelled.as_str(), "cancelled");
        }

        #[test]
        fn round_trips_through_text_and_json() {
            for s in ALL {
                assert_eq!(s.as_str().parse::<JobStatus>().unwrap(), s);
                assert_eq!(
                    serde_json::to_string(&s).unwrap(),
                    format!("\"{}\"", s.as_str())
                );
            }
            assert!("bogus".parse::<JobStatus>().is_err());
        }

        #[test]
        fn terminal_and_active_sets() {
            let terminal: Vec<_> = ALL.into_iter().filter(|s| s.is_terminal()).collect();
            assert_eq!(
                terminal,
                [JobStatus::Done, JobStatus::Failed, JobStatus::Cancelled]
            );
            let active: Vec<_> = ALL.into_iter().filter(|s| s.is_active()).collect();
            assert_eq!(active, [JobStatus::Running, JobStatus::Cancelling]);
        }
    }

    mod fail_reason {
        use super::*;

        #[test]
        fn round_trips_through_text_and_json() {
            for r in [
                FailReason::Walltime,
                FailReason::Oom,
                FailReason::Spawn,
                FailReason::Terminated,
                FailReason::Lost,
            ] {
                assert_eq!(r.as_str().parse::<FailReason>().unwrap(), r);
                assert_eq!(
                    serde_json::to_string(&r).unwrap(),
                    format!("\"{}\"", r.as_str())
                );
            }
            assert!("bogus".parse::<FailReason>().is_err());
        }
    }
}
