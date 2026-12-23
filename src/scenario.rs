//! Lightweight line-oriented scenario script runner.
//!
//! Supported directives (one per line, `#` comments allowed):
//! - `set_sensor <temp_c>`
//! - `press_gpio <pin> <val>`
//! - `assert_log_contains <substring>`
//! - `assert_gpio <pin> <expected_val>`

use crate::error::EmuError;
use crate::hardware::EmulatorHost;

/// Parsed scenario action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScenarioStep {
    SetSensor(i32),
    PressGpio { pin: i32, val: i32 },
    AssertLogContains(String),
    AssertGpio { pin: i32, expected: i32 },
}

/// Parse a scenario script into pre-run setup steps and post-run assertions.
pub fn parse_scenario(script: &str) -> Result<Vec<ScenarioStep>, EmuError> {
    let mut steps = Vec::new();
    for (idx, raw) in script.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let line_no = idx + 1;
        if let Some(rest) = line.strip_prefix("set_sensor ") {
            let v = rest
                .trim()
                .parse::<i32>()
                .map_err(|_| EmuError::Scenario(format!("line {line_no}: invalid temp")))?;
            steps.push(ScenarioStep::SetSensor(v));
        } else if let Some(rest) = line.strip_prefix("press_gpio ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() != 2 {
                return Err(EmuError::Scenario(format!(
                    "line {line_no}: press_gpio expects <pin> <val>"
                )));
            }
            let pin = parts[0]
                .parse::<i32>()
                .map_err(|_| EmuError::Scenario(format!("line {line_no}: invalid pin")))?;
            let val = parts[1]
                .parse::<i32>()
                .map_err(|_| EmuError::Scenario(format!("line {line_no}: invalid val")))?;
            steps.push(ScenarioStep::PressGpio { pin, val });
        } else if let Some(rest) = line.strip_prefix("assert_log_contains ") {
            steps.push(ScenarioStep::AssertLogContains(rest.trim().to_string()));
        } else if let Some(rest) = line.strip_prefix("assert_gpio ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() != 2 {
                return Err(EmuError::Scenario(format!(
                    "line {line_no}: assert_gpio expects <pin> <expected>"
                )));
            }
            let pin = parts[0]
                .parse::<i32>()
                .map_err(|_| EmuError::Scenario(format!("line {line_no}: invalid pin")))?;
            let expected = parts[1]
                .parse::<i32>()
                .map_err(|_| EmuError::Scenario(format!("line {line_no}: invalid expected")))?;
            steps.push(ScenarioStep::AssertGpio { pin, expected });
        } else {
            return Err(EmuError::Scenario(format!(
                "line {line_no}: unknown directive '{line}'"
            )));
        }
    }
    Ok(steps)
}

/// Apply setup actions (`set_sensor`, `press_gpio`) before execution.
pub fn apply_setup(steps: &[ScenarioStep], host: &mut EmulatorHost) {
    for step in steps {
        match *step {
            ScenarioStep::SetSensor(v) => host.push_temp_c(v),
            ScenarioStep::PressGpio { pin, val } => host.set_gpio(pin, val),
            _ => {}
        }
    }
}

/// Check post-run assertions against the captured [`EmulatorHost`] state.
pub fn verify_assertions(steps: &[ScenarioStep], host: &EmulatorHost) -> Result<(), EmuError> {
    for step in steps {
        match step {
            ScenarioStep::AssertLogContains(needle) => {
                if !host.stdout_log.iter().any(|line| line.contains(needle.as_str())) {
                    return Err(EmuError::Scenario(format!(
                        "assertion failed: log does not contain '{needle}'"
                    )));
                }
            }
            ScenarioStep::AssertGpio { pin, expected } => {
                let actual = host.gpio_pins.get(pin).copied().unwrap_or(0);
                if actual != *expected {
                    return Err(EmuError::Scenario(format!(
                        "assertion failed: gpio pin {pin} expected {expected}, got {actual}"
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(())
}
