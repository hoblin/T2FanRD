use std::path::{Path, PathBuf};

use crate::{
    config::{Curve, SensorConfig},
    error::{Error, Result},
    read_millidegrees,
};

#[derive(Debug)]
pub struct Sensor {
    name: String,
    file: std::fs::File,
    curve: Curve,
    failing: bool,
}

impl Sensor {
    fn speed_fraction(&mut self, temp_buf: &mut String) -> f32 {
        match read_millidegrees(&mut self.file, temp_buf) {
            Ok(temp) => {
                self.failing = false;
                // Tenths of a degree keep sensor noise from causing a fan write on every poll.
                let tenths = (temp as f32 / 100.0).round();
                self.curve.speed_fraction(tenths / 10.0)
            }
            Err(err) => {
                if !self.failing {
                    eprintln!("Ignoring sensor {}: {err}", self.name);
                }
                self.failing = true;
                0.0
            }
        }
    }
}

pub fn highest_speed_fraction(sensors: &mut [Sensor], temp_buf: &mut String) -> f32 {
    sensors
        .iter_mut()
        .map(|sensor| sensor.speed_fraction(temp_buf))
        .fold(0.0, f32::max)
}

fn label_matches(label: &str, name: &str) -> bool {
    let label = label.trim();
    label == name
        || label
            .strip_suffix(')')
            .and_then(|label| label.strip_suffix(name))
            .is_some_and(|label| label.ends_with('('))
}

fn find_input(hwmon_root: &Path, name: &str) -> Result<Option<PathBuf>> {
    let pattern = hwmon_root.join("hwmon*/temp*_label");
    Ok(glob::glob(&pattern.to_string_lossy())?
        .filter_map(std::result::Result::ok)
        .find(|path| std::fs::read_to_string(path).is_ok_and(|label| label_matches(&label, name)))
        .map(|path| {
            let file_name = path.file_name().unwrap().to_string_lossy();
            path.with_file_name(file_name.replace("_label", "_input"))
        }))
}

pub fn open_sensors(configs: Vec<SensorConfig>) -> Result<Vec<Sensor>> {
    open_sensors_in(Path::new("/sys/class/hwmon"), configs)
}

fn open_sensors_in(hwmon_root: &Path, configs: Vec<SensorConfig>) -> Result<Vec<Sensor>> {
    let mut sensors = Vec::with_capacity(configs.len());
    for SensorConfig { name, curve } in configs {
        let Some(path) = find_input(hwmon_root, &name)? else {
            eprintln!("Sensor {name} is not present on this machine, ignoring it");
            continue;
        };

        let file = std::fs::File::open(&path).map_err(Error::TempRead)?;
        println!("Found sensor: {name} at {}, {curve:?}", path.display());
        sensors.push(Sensor {
            name,
            file,
            curve,
            failing: false,
        });
    }

    Ok(sensors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SpeedCurve;

    fn config(name: &str) -> SensorConfig {
        SensorConfig {
            name: name.to_owned(),
            curve: Curve {
                low_temp: 40,
                high_temp: 44,
                shape: SpeedCurve::Linear,
            },
        }
    }

    fn hwmon(test: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("t2fanrd-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let hwmon = root.join("hwmon3");
        std::fs::create_dir_all(&hwmon).unwrap();
        for (n, label, temp) in [
            (1, "Battery Temperature (TB0T)", "42000"),
            (2, "Synthetic Top Skin Temperature (Ts1S)", "43000"),
        ] {
            std::fs::write(hwmon.join(format!("temp{n}_label")), format!("{label}\n")).unwrap();
            std::fs::write(hwmon.join(format!("temp{n}_input")), format!("{temp}\n")).unwrap();
        }
        root
    }

    #[test]
    fn label_matches_smc_key_or_whole_label() {
        assert!(label_matches(
            "Synthetic Top Skin Temperature (Ts1S)\n",
            "Ts1S"
        ));
        assert!(label_matches("Package id 0\n", "Package id 0"));
        assert!(!label_matches(
            "Synthetic Top Skin Temperature (Ts1S)",
            "s1S"
        ));
        assert!(!label_matches(
            "Synthetic Bottom Skin Temperature (Ts0S)",
            "Ts1S"
        ));
    }

    #[test]
    fn highest_curve_wins_and_missing_or_unreadable_sensors_are_skipped() {
        let root = hwmon("demand");
        let configs = vec![config("TB0T"), config("Ts1S"), config("Nope")];
        let mut sensors = open_sensors_in(&root, configs).unwrap();
        assert_eq!(sensors.len(), 2);
        assert!((highest_speed_fraction(&mut sensors, &mut String::new()) - 0.75).abs() < 1e-6);

        std::fs::write(root.join("hwmon3/temp2_input"), "garbage").unwrap();
        assert!((highest_speed_fraction(&mut sensors, &mut String::new()) - 0.5).abs() < 1e-6);
        std::fs::remove_dir_all(root).unwrap();
    }
}
