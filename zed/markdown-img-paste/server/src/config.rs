//! User configuration, read from Zed's `initialization_options`.

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OnCollision {
    Suffix,
    Overwrite,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkPlacement {
    Cursor,
    OwnLine,
    ReplaceSelection,
    EndOfFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkPath {
    Relative,
    RootRelative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Png,
    Jpeg,
    Webp,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid setting `{key}`: {reason}")]
pub struct ConfigError {
    pub key: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub name: String,
    pub slugify: bool,
    pub on_collision: OnCollision,
    pub save_to: String,
    pub link_placement: LinkPlacement,
    pub link_path: LinkPath,
    pub url_encode: bool,
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub scale: f32,
    pub format: Format,
    pub quality: u8,
    pub lossless_compress: bool,
    pub alt_text: String,
    pub display_width: Option<u32>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: "img-{timestamp}".into(),
            slugify: true,
            on_collision: OnCollision::Suffix,
            save_to: "assets".into(),
            link_placement: LinkPlacement::Cursor,
            link_path: LinkPath::Relative,
            url_encode: true,
            max_width: None,
            max_height: None,
            scale: 1.0,
            format: Format::Png,
            quality: 85,
            lossless_compress: false,
            alt_text: String::new(),
            display_width: None,
        }
    }
}

fn parse<T: DeserializeOwned>(key: &str, v: &Value) -> Result<T, ConfigError> {
    serde_json::from_value(v.clone()).map_err(|e| ConfigError {
        key: key.into(),
        reason: e.to_string(),
    })
}

fn bad(key: &str, reason: &str) -> ConfigError {
    ConfigError {
        key: key.into(),
        reason: reason.into(),
    }
}

impl Config {
    /// Build a config from the JSON settings object. `null` gives defaults.
    pub fn from_value(v: &Value) -> Result<Config, ConfigError> {
        let mut c = Config::default();
        let map = match v {
            Value::Null => return Ok(c),
            Value::Object(m) => m,
            _ => return Err(bad("initialization_options", "must be an object")),
        };
        for (key, val) in map {
            match key.as_str() {
                "name" => c.name = parse(key, val)?,
                "slugify" => c.slugify = parse(key, val)?,
                "onCollision" => c.on_collision = parse(key, val)?,
                "saveTo" => c.save_to = parse(key, val)?,
                "linkPlacement" => c.link_placement = parse(key, val)?,
                "linkPath" => c.link_path = parse(key, val)?,
                "urlEncode" => c.url_encode = parse(key, val)?,
                "maxWidth" => c.max_width = parse(key, val)?,
                "maxHeight" => c.max_height = parse(key, val)?,
                "scale" => c.scale = parse(key, val)?,
                "format" => c.format = parse(key, val)?,
                "quality" => c.quality = parse(key, val)?,
                "losslessCompress" => c.lossless_compress = parse(key, val)?,
                "altText" => c.alt_text = parse(key, val)?,
                "displayWidth" => c.display_width = parse(key, val)?,
                other => return Err(bad(other, "unknown setting")),
            }
        }
        if !(0.1..=1.0).contains(&c.scale) {
            return Err(bad("scale", "must be between 0.1 and 1.0"));
        }
        if !(1..=100).contains(&c.quality) {
            return Err(bad("quality", "must be between 1 and 100"));
        }
        for (key, val) in [
            ("maxWidth", c.max_width),
            ("maxHeight", c.max_height),
            ("displayWidth", c.display_width),
        ] {
            if val == Some(0) {
                return Err(bad(key, "must be greater than 0"));
            }
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_from_null() {
        let c = Config::from_value(&serde_json::Value::Null).unwrap();
        assert_eq!(c.name, "img-{timestamp}");
        assert_eq!(c.save_to, "assets");
        assert_eq!(c.format, Format::Png);
        assert_eq!(c.quality, 85);
        assert_eq!(c.scale, 1.0);
        assert!(c.slugify && c.url_encode);
        assert_eq!(c.on_collision, OnCollision::Suffix);
        assert_eq!(c.link_placement, LinkPlacement::Cursor);
        assert_eq!(c.link_path, LinkPath::Relative);
    }

    #[test]
    fn overrides_apply() {
        let c =
            Config::from_value(&json!({"format":"webp","maxWidth":800,"linkPlacement":"ownLine"}))
                .unwrap();
        assert_eq!(c.format, Format::Webp);
        assert_eq!(c.max_width, Some(800));
        assert_eq!(c.link_placement, LinkPlacement::OwnLine);
    }

    #[test]
    fn rejects_bad_scale() {
        let e = Config::from_value(&json!({"scale": 2.0})).unwrap_err();
        assert!(e.to_string().contains("scale"), "{e}");
    }

    #[test]
    fn rejects_unknown_enum() {
        let e = Config::from_value(&json!({"format": "gif"})).unwrap_err();
        assert!(e.to_string().contains("format"), "{e}");
    }

    #[test]
    fn rejects_unknown_key() {
        let e = Config::from_value(&json!({"nmae": "x"})).unwrap_err();
        assert!(e.to_string().contains("nmae"), "{e}");
    }

    #[test]
    fn rejects_bad_quality() {
        let e = Config::from_value(&json!({"quality": 0})).unwrap_err();
        assert!(e.to_string().contains("quality"), "{e}");
    }
}
