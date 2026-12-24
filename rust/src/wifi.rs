//! Non-blocking Wi-Fi link and signal-strength reader via sysfs/procfs.

use std::fs;

/// Current wireless status for the top-right phone-style indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WifiStatus {
    /// Whether `wlan0` is operationally up and associated.
    pub connected: bool,
    /// Signal level from `0` (disconnected) to `4` (strongest).
    pub bars: u8,
}

impl WifiStatus {
    /// Reads `wlan0` state from `/sys/class/net/wlan0/operstate` and `/proc/net/wireless`.
    pub fn read() -> Self {
        let operstate = fs::read_to_string("/sys/class/net/wlan0/operstate").unwrap_or_default();
        if operstate.trim() != "up" {
            return Self {
                connected: false,
                bars: 0,
            };
        }

        let Ok(wireless) = fs::read_to_string("/proc/net/wireless") else {
            return Self {
                connected: false,
                bars: 0,
            };
        };

        for line in wireless.lines() {
            if line.contains("wlan0:") {
                if let Some(level_str) = line.split_whitespace().nth(3) {
                    if let Ok(dbm) = level_str.trim_end_matches('.').parse::<f32>() {
                        return Self {
                            connected: true,
                            bars: dbm_to_bars(dbm),
                        };
                    }
                }
            }
        }

        Self {
            connected: false,
            bars: 0,
        }
    }
}

/// Maps signal strength in dBm to a 1..=4 phone-style bar count.
fn dbm_to_bars(dbm: f32) -> u8 {
    if dbm >= -65.0 {
        4
    } else if dbm >= -75.0 {
        3
    } else if dbm >= -85.0 {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::dbm_to_bars;

    #[test]
    fn maps_dbm_thresholds() {
        assert_eq!(dbm_to_bars(-50.0), 4);
        assert_eq!(dbm_to_bars(-65.0), 4);
        assert_eq!(dbm_to_bars(-70.0), 3);
        assert_eq!(dbm_to_bars(-80.0), 2);
        assert_eq!(dbm_to_bars(-92.0), 1);
    }
}
