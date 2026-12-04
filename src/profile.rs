use std::fmt;
use std::str::FromStr;

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ModemProfile {
    Bell103,
    V22bis,
    V32,
    V32bis,
    V34,
    #[default]
    V90,
    V92,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRates {
    pub download_bps: u64,
    pub upload_bps: u64,
}

impl ModemProfile {
    pub const ALL: [ModemProfile; 7] = [
        ModemProfile::Bell103,
        ModemProfile::V22bis,
        ModemProfile::V32,
        ModemProfile::V32bis,
        ModemProfile::V34,
        ModemProfile::V90,
        ModemProfile::V92,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ModemProfile::Bell103 => "bell103",
            ModemProfile::V22bis => "v22bis",
            ModemProfile::V32 => "v32",
            ModemProfile::V32bis => "v32bis",
            ModemProfile::V34 => "v34",
            ModemProfile::V90 => "v90",
            ModemProfile::V92 => "v92",
        }
    }

    pub fn rates(self) -> LineRates {
        match self {
            ModemProfile::Bell103 => LineRates {
                download_bps: 300,
                upload_bps: 300,
            },
            ModemProfile::V22bis => LineRates {
                download_bps: 2_400,
                upload_bps: 2_400,
            },
            ModemProfile::V32 => LineRates {
                download_bps: 9_600,
                upload_bps: 9_600,
            },
            ModemProfile::V32bis => LineRates {
                download_bps: 14_400,
                upload_bps: 14_400,
            },
            ModemProfile::V34 => LineRates {
                download_bps: 33_600,
                upload_bps: 33_600,
            },
            ModemProfile::V90 => LineRates {
                download_bps: 56_000,
                upload_bps: 33_600,
            },
            ModemProfile::V92 => LineRates {
                download_bps: 56_000,
                upload_bps: 48_000,
            },
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ModemProfile::Bell103 => "Bell 103, 300 bit/s full duplex, acoustic coupler era",
            ModemProfile::V22bis => "V.22bis, 2.4 kbit/s full duplex",
            ModemProfile::V32 => "V.32, 9.6 kbit/s full duplex",
            ModemProfile::V32bis => "V.32bis, 14.4 kbit/s full duplex",
            ModemProfile::V34 => "V.34, 33.6 kbit/s full duplex",
            ModemProfile::V90 => "V.90, 56 kbit/s down / 33.6 kbit/s up",
            ModemProfile::V92 => "V.92, 56 kbit/s down / 48 kbit/s up",
        }
    }
}

impl fmt::Display for ModemProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for ModemProfile {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let normalized = value.to_ascii_lowercase().replace(['-', '_', '.'], "");
        match normalized.as_str() {
            "bell103" | "103" | "300" => Ok(ModemProfile::Bell103),
            "v22bis" | "v22" | "2400" => Ok(ModemProfile::V22bis),
            "v32" | "9600" => Ok(ModemProfile::V32),
            "v32bis" | "14400" => Ok(ModemProfile::V32bis),
            "v34" | "33600" => Ok(ModemProfile::V34),
            "v90" | "56000" | "56k" => Ok(ModemProfile::V90),
            "v92" => Ok(ModemProfile::V92),
            _ => Err(format!(
                "unknown modem profile `{value}`; choose one of: {}",
                ModemProfile::ALL
                    .iter()
                    .map(|p| p.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_profile_has_positive_rates() {
        for profile in ModemProfile::ALL {
            let rates = profile.rates();
            assert!(rates.download_bps > 0);
            assert!(rates.upload_bps > 0);
            assert!(!profile.description().is_empty());
        }
    }

    #[test]
    fn v90_is_asymmetric() {
        let rates = ModemProfile::V90.rates();
        assert_eq!(rates.download_bps, 56_000);
        assert_eq!(rates.upload_bps, 33_600);
    }

    #[test]
    fn parses_common_spellings() {
        assert_eq!("V.90".parse(), Ok(ModemProfile::V90));
        assert_eq!("v32bis".parse(), Ok(ModemProfile::V32bis));
        assert_eq!("Bell-103".parse(), Ok(ModemProfile::Bell103));
        assert!("v99".parse::<ModemProfile>().is_err());
    }
}
