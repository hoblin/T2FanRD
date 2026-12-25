use std::{io::ErrorKind, num::NonZeroUsize, str::FromStr};

use nonempty::NonEmpty as NonEmptyVec;

use crate::{fan_controller::FanController, Error, FanPath, Result};

#[cfg(debug_assertions)]
const CONFIG_FILE: &str = "./t2fand.conf";
#[cfg(not(debug_assertions))]
const CONFIG_FILE: &str = "/etc/t2fand.conf";

#[derive(Clone, Copy, Debug)]
pub enum SpeedCurve {
    Linear,
    Exponential,
    Logarithmic,
}

impl std::fmt::Display for SpeedCurve {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Linear => f.write_str("linear"),
            Self::Exponential => f.write_str("exponential"),
            Self::Logarithmic => f.write_str("logarithmic"),
        }
    }
}

impl FromStr for SpeedCurve {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "linear" => Self::Linear,
            "exponential" => Self::Exponential,
            "logarithmic" => Self::Logarithmic,
            _ => return Err(()),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Curve {
    pub low_temp: u8,
    pub high_temp: u8,
    pub shape: SpeedCurve,
}

impl Curve {
    pub fn speed_fraction(self, temp: f32) -> f32 {
        let low_temp = self.low_temp as f32;
        let high_temp = self.high_temp as f32;
        if temp <= low_temp {
            return 0.0;
        }
        if temp >= high_temp {
            return 1.0;
        }

        let above_low = temp - low_temp;
        let range = high_temp - low_temp;
        match self.shape {
            SpeedCurve::Linear => above_low / range,
            SpeedCurve::Exponential => above_low.powi(3) / range.powi(3),
            SpeedCurve::Logarithmic => above_low.log(range).max(0.0),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FanConfig {
    pub curve: Curve,
    pub always_full_speed: bool,
}

#[derive(Clone, Debug)]
pub struct SensorConfig {
    pub name: String,
    pub curve: Curve,
}

const SENSOR_PREFIX: &str = "Sensor_";

impl FanConfig {
    fn write_property<'a>(
        self,
        setter: &'a mut ini::SectionSetter<'a>,
    ) -> &'a mut ini::SectionSetter<'a> {
        setter
            .set("low_temp", self.curve.low_temp.to_string())
            .set("high_temp", self.curve.high_temp.to_string())
            .set("speed_curve", self.curve.shape.to_string())
            .set("always_full_speed", self.always_full_speed.to_string())
    }
}

impl Default for FanConfig {
    fn default() -> Self {
        Self {
            curve: Curve {
                low_temp: 55,
                high_temp: 75,
                shape: SpeedCurve::Linear,
            },
            always_full_speed: false,
        }
    }
}

fn get_value<V: FromStr>(properties: &ini::Properties, key: &'static str) -> Result<V> {
    let value_str = properties.get(key).ok_or(Error::MissingConfigValue(key))?;
    value_str
        .parse()
        .map_err(|_| Error::InvalidConfigValue(key))
}

impl TryFrom<&ini::Properties> for Curve {
    type Error = Error;

    fn try_from(properties: &ini::Properties) -> Result<Self, Self::Error> {
        Ok(Self {
            low_temp: get_value(properties, "low_temp")?,
            high_temp: get_value(properties, "high_temp")?,
            shape: get_value(properties, "speed_curve")?,
        })
    }
}

impl TryFrom<&ini::Properties> for FanConfig {
    type Error = Error;

    fn try_from(properties: &ini::Properties) -> Result<Self, Self::Error> {
        Ok(Self {
            curve: Curve::try_from(properties)?,
            always_full_speed: get_value(properties, "always_full_speed")?,
        })
    }
}

fn parse_config_file(
    file_raw: &str,
    fan_count: NonZeroUsize,
) -> Result<(Vec<FanConfig>, Vec<SensorConfig>)> {
    let file = ini::Ini::load_from_str(file_raw)?;
    let mut configs = Vec::with_capacity(fan_count.get());

    for i in 1..=fan_count.get() {
        let section = file
            .section(Some(format!("Fan{i}")))
            .ok_or(Error::MissingFanConfig(i))?;

        configs.push(FanConfig::try_from(section)?);
    }

    let mut sensors = Vec::new();
    for (section, properties) in &file {
        if let Some(name) = section.and_then(|s| s.strip_prefix(SENSOR_PREFIX)) {
            sensors.push(SensorConfig {
                name: name.to_owned(),
                curve: Curve::try_from(properties)?,
            });
        }
    }

    Ok((configs, sensors))
}

fn generate_config_file(fan_count: NonZeroUsize) -> Result<Vec<FanConfig>> {
    let mut config_file = ini::Ini::new();
    let mut configs = Vec::with_capacity(fan_count.get());
    for i in 1..=fan_count.get() {
        let config = FanConfig::default();
        configs.push(config);

        let mut setter = config_file.with_section(Some(format!("Fan{i}")));
        config.write_property(&mut setter);
    }

    config_file
        .write_to_file(CONFIG_FILE)
        .map_err(Error::ConfigCreate)?;

    Ok(configs)
}

pub fn load_configs(
    fan_paths: NonEmptyVec<FanPath>,
) -> Result<(NonEmptyVec<FanController>, Vec<SensorConfig>)> {
    let fan_count = fan_paths.len_nonzero();
    let (configs, sensors) = match std::fs::read_to_string(CONFIG_FILE) {
        Ok(file_raw) => parse_config_file(&file_raw, fan_count)?,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            (generate_config_file(fan_count)?, Vec::new())
        }
        Err(err) => return Err(Error::ConfigRead(err)),
    };

    let fans = fan_paths
        .into_iter()
        .zip(configs)
        .map(|(path, config)| FanController::new(&path, config))
        .collect::<Result<_>>()?;

    Ok((NonEmptyVec::from_vec(fans).unwrap(), sensors))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAN: &str =
        "[Fan1]\nlow_temp=55\nhigh_temp=80\nspeed_curve=linear\nalways_full_speed=false\n";

    fn parse(file: &str) -> Result<(Vec<FanConfig>, Vec<SensorConfig>)> {
        parse_config_file(file, NonZeroUsize::MIN)
    }

    #[test]
    fn sensors_are_optional() {
        let (fans, sensors) = parse(FAN).unwrap();
        assert_eq!(fans.len(), 1);
        assert!(sensors.is_empty());
    }

    #[test]
    fn sensor_sections_are_parsed() {
        let file = format!("{FAN}[Sensor_Ts1S]\nlow_temp=40\nhigh_temp=44\nspeed_curve=linear\n");
        let (_, sensors) = parse(&file).unwrap();
        assert_eq!(sensors.len(), 1);
        assert_eq!(sensors[0].name, "Ts1S");
        assert_eq!(sensors[0].curve.high_temp, 44);
    }

    #[test]
    fn incomplete_sensor_section_is_an_error() {
        let file = format!("{FAN}[Sensor_Ts1S]\nlow_temp=40\n");
        assert!(matches!(
            parse(&file),
            Err(Error::MissingConfigValue("high_temp"))
        ));
    }

    #[test]
    fn every_curve_stays_within_its_range() {
        for shape in [
            SpeedCurve::Linear,
            SpeedCurve::Exponential,
            SpeedCurve::Logarithmic,
        ] {
            let curve = Curve {
                low_temp: 40,
                high_temp: 44,
                shape,
            };
            for tenths in 380..=460 {
                let fraction = curve.speed_fraction(tenths as f32 / 10.0);
                assert!((0.0..=1.0).contains(&fraction), "{shape} {tenths}");
            }
        }
    }
}
