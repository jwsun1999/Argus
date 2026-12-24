//! Minimal CLI example invoking `argus-mem-reduct` strictly from CLI arguments.

use std::env;
use std::process::ExitCode;

use argus_mem_reduct::{CleanContext, CleanMask, execute_clean};

struct CliArgs {
    mask: CleanMask,
    os_major: u32,
    os_minor: u32,
    os_build: u32,
    volumes: Vec<String>,
}

fn usage() -> &'static str {
    "Usage: cli_clean [--mask <u32|0xHEX>] --os-major <u32> --os-minor <u32> --os-build <u32> [--volumes <C:,D:>]"
}

fn parse_u32_auto(value: &str, flag: &str) -> Result<u32, String> {
    if let Some(hex) = value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).map_err(|e| format!("invalid hex value for {flag}: {e}"))
    } else {
        value
            .parse::<u32>()
            .map_err(|e| format!("invalid integer value for {flag}: {e}"))
    }
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    let mut iter = env::args().skip(1);
    let mut mask = CleanMask::DEFAULT;
    let mut os_major = None;
    let mut os_minor = None;
    let mut os_build = None;
    let mut volumes = Vec::new();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--mask" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "missing value for --mask".to_owned())?;
                let bits = parse_u32_auto(&raw, "--mask")?;
                mask = CleanMask::from_bits(bits)
                    .ok_or_else(|| format!("unknown mask bits in 0x{bits:X}"))?;
            }
            "--os-major" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "missing value for --os-major".to_owned())?;
                os_major = Some(parse_u32_auto(&raw, "--os-major")?);
            }
            "--os-minor" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "missing value for --os-minor".to_owned())?;
                os_minor = Some(parse_u32_auto(&raw, "--os-minor")?);
            }
            "--os-build" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "missing value for --os-build".to_owned())?;
                os_build = Some(parse_u32_auto(&raw, "--os-build")?);
            }
            "--volumes" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "missing value for --volumes".to_owned())?;
                volumes = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(Some(CliArgs {
        mask,
        os_major: os_major.ok_or_else(|| "missing required --os-major".to_owned())?,
        os_minor: os_minor.ok_or_else(|| "missing required --os-minor".to_owned())?,
        os_build: os_build.ok_or_else(|| "missing required --os-build".to_owned())?,
        volumes,
    }))
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            eprintln!("error: {err}\n{}", usage());
            return ExitCode::FAILURE;
        }
    };

    let ctx = CleanContext {
        os_major: args.os_major,
        os_minor: args.os_minor,
        os_build: args.os_build,
        fixed_volumes: &args.volumes,
    };
    let result = execute_clean(args.mask, &ctx);

    match serde_json::to_string_pretty(&result) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("failed to serialize execution result: {err}");
            ExitCode::FAILURE
        }
    }
}
