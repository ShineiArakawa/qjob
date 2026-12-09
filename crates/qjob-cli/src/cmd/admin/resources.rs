//! `qjob admin set-resources`.

use qjob_api::reservation::ReservationMode;
use qjob_api::resource::ResourceUpdateRequest;
use qjob_core::units::{parse_mem_mb, parse_walltime_sec, py_repr};

use super::super::{Failure, Outcome, api_message, block_on, client, println_styled};
use crate::cli::{OnOff, ReservationModeArg, SetResourcesArgs};
use crate::env::Env;
use crate::style;
use crate::table::{Screen, resources_view};
use crate::timearg::parse_duration;

/// Sends the new limits to the API and shows the resulting resources.
pub fn run(args: &SetResourcesArgs, env: &Env) -> Outcome {
    let request = build_request(args).map_err(Failure::Message)?;
    let client = client(env)?;
    let resources = block_on(client.set_resources(&request))?
        .map_err(|e| Failure::Message(api_message(&e, &[400])))?;
    println_styled(format_args!("Resources {}.", style::success("updated")))?;
    println_styled(resources_view(&resources, &[], &Screen::detect()))
}

/// Turns the arguments into a request, with Python's checks and messages.
fn build_request(args: &SetResourcesArgs) -> Result<ResourceUpdateRequest, String> {
    if args.cpus.is_none()
        && args.gpus.is_none()
        && args.gpu_ids.is_none()
        && args.mem.is_none()
        && args.max_walltime.is_none()
        && args.enforce_mem.is_none()
        && args.reservation_mode.is_none()
        && args.reservation_max_gpus.is_none()
        && args.reservation_max_time.is_none()
    {
        return Err(
            "specify at least one of --cpus, --gpus, --gpu-ids, --mem, --max-walltime, \
             --enforce-mem, --reservation-mode, --reservation-max-gpus, --reservation-max-time."
                .into(),
        );
    }
    let total_mem_mb = args.mem.as_deref().map(parse_mem).transpose()?;
    let max_walltime_sec = args
        .max_walltime
        .as_deref()
        .map(|v| parse_walltime_sec(v).map_err(|e| e.to_string()))
        .transpose()?;
    let gpu_ids = args.gpu_ids.as_deref().map(parse_gpu_ids).transpose()?;
    Ok(ResourceUpdateRequest {
        total_cpus: args.cpus,
        total_gpus: args.gpus,
        gpu_ids,
        total_mem_mb,
        max_walltime_sec,
        enforce_mem: args.enforce_mem.map(|switch| switch == OnOff::On),
        reservation_mode: args.reservation_mode.map(|mode| match mode {
            ReservationModeArg::Admin => ReservationMode::Admin,
            ReservationModeArg::SelfService => ReservationMode::SelfService,
        }),
        reservation_max_gpus: args
            .reservation_max_gpus
            .as_deref()
            .map(parse_max_gpus)
            .transpose()?,
        reservation_max_sec: args
            .reservation_max_time
            .as_deref()
            .map(|v| none_or(v, parse_duration))
            .transpose()?,
    })
}

/// `none` is 0, which the API reads as no limit; else `parse` decides.
fn none_or(value: &str, parse: impl Fn(&str) -> Result<u32, String>) -> Result<u32, String> {
    if value.trim() == "none" {
        Ok(0)
    } else {
        parse(value)
    }
}

fn parse_max_gpus(value: &str) -> Result<u32, String> {
    none_or(value, |text| {
        text.trim().parse().ok().filter(|n| *n > 0).ok_or_else(|| {
            format!(
                "--reservation-max-gpus must be a positive number or none, got {}.",
                py_repr(text)
            )
        })
    })
}

/// A bare integer is megabytes here; anything else is a size such as `64G`.
pub fn parse_mem(value: &str) -> Result<u32, String> {
    let text = value.trim();
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        return text.parse().map_err(|_| {
            format!(
                "Invalid --mem value: {}  (e.g. 8G, 512M, 2048)",
                py_repr(value)
            )
        });
    }
    parse_mem_mb(value).map_err(|e| e.to_string())
}

/// Parses a comma-separated GPU ID list.
pub fn parse_gpu_ids(value: &str) -> Result<Vec<u32>, String> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut ids = Vec::new();
    for raw in value.split(',') {
        let part = raw.trim();
        if part.is_empty() {
            return Err("GPU ID list must not contain empty entries.".into());
        }
        let id: i64 = part
            .parse()
            .map_err(|_| format!("GPU ID must be an integer, got {}.", py_repr(part)))?;
        if id < 0 {
            return Err("GPU IDs must be greater than or equal to 0.".into());
        }
        let id = u32::try_from(id)
            .map_err(|_| format!("GPU ID is too large, got {}.", py_repr(part)))?;
        if ids.contains(&id) {
            return Err("GPU IDs must not contain duplicates.".into());
        }
        ids.push(id);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use crate::cli::OnOff;

    use super::*;

    fn args() -> SetResourcesArgs {
        SetResourcesArgs {
            cpus: None,
            gpus: None,
            gpu_ids: None,
            mem: None,
            max_walltime: None,
            enforce_mem: None,
            reservation_mode: None,
            reservation_max_gpus: None,
            reservation_max_time: None,
        }
    }

    #[test]
    fn gpu_ids() {
        assert_eq!(parse_gpu_ids("0, 2,5"), Ok(vec![0, 2, 5]));
        assert_eq!(parse_gpu_ids("  "), Ok(vec![]));
        assert_eq!(
            parse_gpu_ids("0,,1"),
            Err("GPU ID list must not contain empty entries.".into())
        );
        assert_eq!(
            parse_gpu_ids("a"),
            Err("GPU ID must be an integer, got 'a'.".into())
        );
        assert_eq!(
            parse_gpu_ids("-1"),
            Err("GPU IDs must be greater than or equal to 0.".into())
        );
        assert_eq!(
            parse_gpu_ids("2,2"),
            Err("GPU IDs must not contain duplicates.".into())
        );
        assert_eq!(
            parse_gpu_ids("99999999999"),
            Err("GPU ID is too large, got '99999999999'.".into())
        );
    }

    #[test]
    fn nothing_given_is_an_error() {
        assert_eq!(
            build_request(&args()),
            Err(
                "specify at least one of --cpus, --gpus, --gpu-ids, --mem, --max-walltime, \
                 --enforce-mem, --reservation-mode, --reservation-max-gpus, \
                 --reservation-max-time."
                    .into()
            )
        );
    }

    #[test]
    fn a_full_request() {
        let request = build_request(&SetResourcesArgs {
            cpus: Some(8),
            gpus: Some(3),
            gpu_ids: Some("0,1,2".into()),
            mem: Some("64G".into()),
            max_walltime: Some("48:00:00".into()),
            enforce_mem: Some(OnOff::Off),
            ..args()
        })
        .unwrap();
        assert_eq!(request.total_cpus, Some(8));
        assert_eq!(request.total_gpus, Some(3));
        assert_eq!(request.gpu_ids, Some(vec![0, 1, 2]));
        assert_eq!(request.total_mem_mb, Some(65536));
        assert_eq!(request.max_walltime_sec, Some(172_800));
        assert_eq!(request.enforce_mem, Some(false));
    }

    #[test]
    fn a_bare_memory_number_is_megabytes() {
        let request = |mem: &str| {
            build_request(&SetResourcesArgs {
                mem: Some(mem.into()),
                ..args()
            })
        };
        assert_eq!(request(" 65536 ").unwrap().total_mem_mb, Some(65536));
        assert_eq!(request("512M").unwrap().total_mem_mb, Some(512));
        assert_eq!(
            request("lots"),
            Err("Invalid --mem value: 'lots'  (e.g. 8G, 512M, 2048)".into())
        );
        assert!(request("99999999999").is_err());
    }

    #[test]
    fn a_bad_walltime_is_reported() {
        let error = build_request(&SetResourcesArgs {
            max_walltime: Some("soon".into()),
            ..args()
        });
        assert_eq!(
            error,
            Err("Invalid --walltime: 'soon'  (e.g. 02:30:00)".into())
        );
    }

    #[test]
    fn reservation_settings_alone_make_a_request() {
        let request = build_request(&SetResourcesArgs {
            reservation_mode: Some(ReservationModeArg::SelfService),
            reservation_max_gpus: Some("2".into()),
            reservation_max_time: Some("7d".into()),
            ..args()
        })
        .unwrap();
        assert_eq!(
            request,
            ResourceUpdateRequest {
                reservation_mode: Some(ReservationMode::SelfService),
                reservation_max_gpus: Some(2),
                reservation_max_sec: Some(604_800),
                ..ResourceUpdateRequest::default()
            }
        );
    }

    #[test]
    fn none_removes_a_reservation_limit() {
        let request = build_request(&SetResourcesArgs {
            reservation_mode: Some(ReservationModeArg::Admin),
            reservation_max_gpus: Some("none".into()),
            reservation_max_time: Some(" none ".into()),
            ..args()
        })
        .unwrap();
        assert_eq!(request.reservation_mode, Some(ReservationMode::Admin));
        assert_eq!(request.reservation_max_gpus, Some(0));
        assert_eq!(request.reservation_max_sec, Some(0));
    }

    #[test]
    fn bad_reservation_limits_are_reported() {
        let request = |gpus: Option<&str>, time: Option<&str>| {
            build_request(&SetResourcesArgs {
                reservation_max_gpus: gpus.map(str::to_owned),
                reservation_max_time: time.map(str::to_owned),
                ..args()
            })
        };
        for gpus in ["0", "-1", "two", ""] {
            assert_eq!(
                request(Some(gpus), None),
                Err(format!(
                    "--reservation-max-gpus must be a positive number or none, got {}.",
                    py_repr(gpus)
                )),
                "{gpus:?}"
            );
        }
        assert_eq!(
            request(None, Some("0h")),
            Err("Invalid duration '0h': it must be longer than 0.".into())
        );
        assert!(request(None, Some("1.5h")).is_err());
    }
}
