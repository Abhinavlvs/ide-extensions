//! User configuration, read from Zed's `initialization_options`.

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Align {
    Left,
    Right,
    Center,
    Top,
    Middle,
    Bottom,
}

impl Align {
    pub fn as_str(self) -> &'static str {
        match self {
            Align::Left => "left",
            Align::Right => "right",
            Align::Center => "center",
            Align::Top => "top",
            Align::Middle => "middle",
            Align::Bottom => "bottom",
        }
    }
}

/// How large the image is shown in the note (the file itself is not changed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayWidth {
    Px(u32),
    Percent(u32),
}

/// Space around an inserted image. `top` and `bottom` are blank lines (plain Markdown);
/// `left` and `right` are pixels and need an HTML `<img>` with inline margins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Padding {
    pub top: u32,
    pub bottom: u32,
    pub left: u32,
    pub right: u32,
}

impl Default for Padding {
    fn default() -> Self {
        Padding {
            top: 1,
            bottom: 1,
            left: 0,
            right: 0,
        }
    }
}

/// A named set of setting overrides that becomes its own code action.
#[derive(Debug, Clone, PartialEq)]
pub struct Preset {
    pub title: String,
    pub overrides: Map<String, Value>,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid setting `{key}`: {reason}")]
pub struct ConfigError {
    pub key: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteCfg {
    pub max_bytes: u64,
    pub timeout_secs: u64,
    pub allow_private: bool,
}

impl Default for RemoteCfg {
    fn default() -> Self {
        RemoteCfg {
            max_bytes: 20 * 1024 * 1024,
            timeout_secs: 15,
            allow_private: false,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoteRaw {
    max_bytes: Option<u64>,
    timeout_seconds: Option<u64>,
    allow_private_hosts: Option<bool>,
}

fn parse_remote(v: &Value) -> Result<RemoteCfg, ConfigError> {
    let raw: RemoteRaw = parse("remote", v)?;
    let d = RemoteCfg::default();
    let out = RemoteCfg {
        max_bytes: raw.max_bytes.unwrap_or(d.max_bytes),
        timeout_secs: raw.timeout_seconds.unwrap_or(d.timeout_secs),
        allow_private: raw.allow_private_hosts.unwrap_or(d.allow_private),
    };
    if out.max_bytes == 0 {
        return Err(bad("maxBytes", "must be greater than 0"));
    }
    if out.timeout_secs == 0 {
        return Err(bad("timeoutSeconds", "must be greater than 0"));
    }
    Ok(out)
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
    pub display_width: Option<DisplayWidth>,
    pub align: Option<Align>,
    pub padding: Padding,
    /// Name template for the "named from selection/heading" actions.
    pub named_template: String,
    pub presets: Vec<Preset>,
    pub remote: RemoteCfg,
}

impl Default for Config {
    fn default() -> Self {
        let mut c = Config::base();
        c.presets = builtin_presets();
        c
    }
}

impl Config {
    /// Defaults without presets (also the starting point for validating a preset).
    fn base() -> Self {
        Config {
            name: "img-{seq}".into(),
            slugify: true,
            on_collision: OnCollision::Suffix,
            save_to: "md-assets/{note}".into(),
            link_placement: LinkPlacement::OwnLine,
            link_path: LinkPath::Relative,
            url_encode: true,
            max_width: None,
            max_height: None,
            scale: 1.0,
            format: Format::Png,
            quality: 85,
            lossless_compress: false,
            alt_text: "image".into(),
            display_width: None,
            align: Some(Align::Center),
            padding: Padding::default(),
            named_template: "{text}".into(),
            presets: Vec::new(),
            remote: RemoteCfg::default(),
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

fn parse_padding(val: &Value, current: Padding) -> Result<Padding, ConfigError> {
    let err = |what: &str| bad("padding", what);
    let side = |v: &Value, name: &str, max: u64| -> Result<u32, ConfigError> {
        match v.as_u64() {
            Some(n) if n <= max => Ok(n as u32),
            _ => Err(err(&format!(
                "{name} must be a whole number from 0 to {max}"
            ))),
        }
    };
    match val {
        Value::Object(m) => {
            let mut p = current;
            for (k, v) in m {
                match k.as_str() {
                    "top" => p.top = side(v, "top", 20)?,
                    "bottom" => p.bottom = side(v, "bottom", 20)?,
                    "left" => p.left = side(v, "left", 1000)?,
                    "right" => p.right = side(v, "right", 1000)?,
                    other => {
                        return Err(err(&format!(
                            "unknown key `{other}` (use top, bottom, left, right)"
                        )));
                    }
                }
            }
            Ok(p)
        }
        Value::Number(_) => {
            let n = side(val, "the number", 20)?;
            Ok(Padding {
                top: n,
                bottom: n,
                ..current
            })
        }
        _ => Err(err(
            "must be a number (blank lines above and below) or an object with top, bottom, left, right",
        )),
    }
}

fn parse_display_width(val: &Value) -> Result<Option<DisplayWidth>, ConfigError> {
    let key = "displayWidth";
    let err = || {
        bad(
            key,
            "must be a positive number of pixels, \"400px\" or \"50%\"",
        )
    };
    match val {
        Value::Null => Ok(None),
        Value::Number(n) => match n.as_u64() {
            Some(v) if v > 0 && v <= u32::MAX as u64 => Ok(Some(DisplayWidth::Px(v as u32))),
            _ => Err(err()),
        },
        Value::String(s) => {
            let t = s.trim();
            if let Some(p) = t.strip_suffix('%') {
                let n: u32 = p.trim().parse().map_err(|_| err())?;
                if !(1..=100).contains(&n) {
                    return Err(bad(key, "percent must be between 1 and 100"));
                }
                Ok(Some(DisplayWidth::Percent(n)))
            } else {
                let n: u32 = t
                    .strip_suffix("px")
                    .unwrap_or(t)
                    .trim()
                    .parse()
                    .map_err(|_| err())?;
                if n == 0 {
                    return Err(err());
                }
                Ok(Some(DisplayWidth::Px(n)))
            }
        }
        _ => Err(err()),
    }
}

/// Settings that can appear both at the top level and inside a preset.
fn apply_key(c: &mut Config, key: &str, val: &Value) -> Result<(), ConfigError> {
    match key {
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
        "displayWidth" => c.display_width = parse_display_width(val)?,
        "align" => c.align = parse(key, val)?,
        "padding" => c.padding = parse_padding(val, c.padding)?,
        other => return Err(bad(other, "unknown setting")),
    }
    Ok(())
}

fn validate(c: &Config) -> Result<(), ConfigError> {
    if !(0.1..=1.0).contains(&c.scale) {
        return Err(bad("scale", "must be between 0.1 and 1.0"));
    }
    if !(1..=100).contains(&c.quality) {
        return Err(bad("quality", "must be between 1 and 100"));
    }
    for (key, val) in [("maxWidth", c.max_width), ("maxHeight", c.max_height)] {
        if val == Some(0) {
            return Err(bad(key, "must be greater than 0"));
        }
    }
    Ok(())
}

fn parse_preset(i: usize, item: &Value) -> Result<Preset, ConfigError> {
    let at = |k: &str| format!("presets[{i}].{k}");
    let obj = item
        .as_object()
        .ok_or_else(|| bad(&format!("presets[{i}]"), "must be an object"))?;
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| bad(&at("title"), "is required and must be text"))?;
    let mut overrides = Map::new();
    let mut probe = Config::base();
    for (k, v) in obj {
        if k == "title" {
            continue;
        }
        apply_key(&mut probe, k, v).map_err(|e| bad(&at(&e.key), &e.reason))?;
        overrides.insert(k.clone(), v.clone());
    }
    validate(&probe).map_err(|e| bad(&at(&e.key), &e.reason))?;
    Ok(Preset {
        title: title.to_string(),
        overrides,
    })
}

fn builtin_presets() -> Vec<Preset> {
    let raw = serde_json::json!([
        {"title": "25% width", "displayWidth": "25%"},
        {"title": "50% width", "displayWidth": "50%"},
        {"title": "centered", "align": "center"},
        {"title": "plain Markdown", "align": null, "displayWidth": null},
        {"title": "float left", "align": "left", "displayWidth": "50%"},
        {"title": "float right", "align": "right", "displayWidth": "50%"}
    ]);
    raw.as_array()
        .map(|a| {
            a.iter()
                .enumerate()
                .filter_map(|(i, p)| parse_preset(i, p).ok())
                .collect()
        })
        .unwrap_or_default()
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
        let mut user_presets: Option<&Value> = None;
        let mut builtin = true;
        for (key, val) in map {
            match key.as_str() {
                "remote" => c.remote = parse_remote(val)?,
                "namedTemplate" => c.named_template = parse(key, val)?,
                "builtinPresets" => builtin = parse(key, val)?,
                "presets" => user_presets = Some(val),
                _ => apply_key(&mut c, key, val)?,
            }
        }
        validate(&c)?;
        if !builtin {
            c.presets.clear();
        }
        if let Some(list) = user_presets {
            let items = list
                .as_array()
                .ok_or_else(|| bad("presets", "must be a list"))?;
            for (i, item) in items.iter().enumerate() {
                c.presets.push(parse_preset(i, item)?);
            }
        }
        Ok(c)
    }

    /// This config with a preset's overrides applied. Presets are validated when loaded.
    pub fn with_preset(&self, p: &Preset) -> Config {
        let mut c = self.clone();
        for (k, v) in &p.overrides {
            let _ = apply_key(&mut c, k, v);
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_from_null() {
        let c = Config::from_value(&serde_json::Value::Null).unwrap();
        assert_eq!(c.name, "img-{seq}");
        assert_eq!(c.save_to, "md-assets/{note}");
        assert_eq!(c.format, Format::Png);
        assert_eq!(c.quality, 85);
        assert_eq!(c.scale, 1.0);
        assert!(c.slugify && c.url_encode);
        assert_eq!(c.on_collision, OnCollision::Suffix);
        assert_eq!(c.link_placement, LinkPlacement::OwnLine);
        assert_eq!(c.link_path, LinkPath::Relative);
        assert_eq!(c.alt_text, "image");
        assert_eq!(c.align, Some(Align::Center));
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

    #[test]
    fn remote_defaults() {
        let c = Config::from_value(&serde_json::Value::Null).unwrap();
        assert_eq!(
            c.remote,
            RemoteCfg {
                max_bytes: 20_971_520,
                timeout_secs: 15,
                allow_private: false
            }
        );
    }

    #[test]
    fn remote_overrides_apply_partially() {
        let c =
            Config::from_value(&json!({"remote": {"maxBytes": 1000, "allowPrivateHosts": true}}))
                .unwrap();
        assert_eq!(
            c.remote,
            RemoteCfg {
                max_bytes: 1000,
                timeout_secs: 15,
                allow_private: true
            }
        );
    }

    #[test]
    fn remote_rejects_unknown_and_zero() {
        let e = Config::from_value(&json!({"remote": {"nope": 1}})).unwrap_err();
        assert!(e.to_string().contains("remote"), "{e}");
        let e = Config::from_value(&json!({"remote": {"timeoutSeconds": 0}})).unwrap_err();
        assert!(e.to_string().contains("timeoutSeconds"), "{e}");
    }

    #[test]
    fn default_name_is_sequential() {
        assert_eq!(Config::default().name, "img-{seq}");
    }

    #[test]
    fn display_width_forms() {
        let w = |v: serde_json::Value| {
            Config::from_value(&json!({"displayWidth": v})).map(|c| c.display_width)
        };
        assert_eq!(w(json!(400)).unwrap(), Some(DisplayWidth::Px(400)));
        assert_eq!(w(json!("400px")).unwrap(), Some(DisplayWidth::Px(400)));
        assert_eq!(w(json!("400")).unwrap(), Some(DisplayWidth::Px(400)));
        assert_eq!(w(json!("50%")).unwrap(), Some(DisplayWidth::Percent(50)));
        assert_eq!(w(json!(null)).unwrap(), None);
        for bad in [
            json!("0%"),
            json!("150%"),
            json!(0),
            json!("abc"),
            json!(true),
        ] {
            let e = w(bad.clone()).unwrap_err();
            assert!(e.to_string().contains("displayWidth"), "{bad}: {e}");
        }
    }

    #[test]
    fn align_values() {
        for (v, a) in [
            ("left", Align::Left),
            ("right", Align::Right),
            ("center", Align::Center),
            ("top", Align::Top),
            ("middle", Align::Middle),
            ("bottom", Align::Bottom),
        ] {
            assert_eq!(
                Config::from_value(&json!({"align": v})).unwrap().align,
                Some(a)
            );
        }
        assert!(Config::from_value(&json!({"align": "diagonal"})).is_err());
    }

    #[test]
    fn builtin_presets_exist_by_default() {
        let titles: Vec<String> = Config::default()
            .presets
            .iter()
            .map(|p| p.title.clone())
            .collect();
        for t in [
            "25% width",
            "50% width",
            "centered",
            "float left",
            "float right",
        ] {
            assert!(titles.contains(&t.to_string()), "{titles:?}");
        }
        let c = Config::from_value(&serde_json::Value::Null).unwrap();
        assert_eq!(c.presets.len(), titles.len());
    }

    #[test]
    fn builtin_presets_can_be_disabled() {
        let c = Config::from_value(&json!({"builtinPresets": false})).unwrap();
        assert!(c.presets.is_empty());
    }

    #[test]
    fn user_presets_are_appended_and_apply() {
        let c = Config::from_value(&json!({"maxWidth": 900, "presets": [{"title": "Mine", "align": "left", "maxWidth": 300, "displayWidth": "40%"}]})).unwrap();
        let p = c.presets.last().unwrap();
        assert_eq!(p.title, "Mine");
        let applied = c.with_preset(p);
        assert_eq!(applied.align, Some(Align::Left));
        assert_eq!(applied.max_width, Some(300));
        assert_eq!(applied.display_width, Some(DisplayWidth::Percent(40)));
        assert_eq!(c.max_width, Some(900), "the base config is not changed");
    }

    #[test]
    fn preset_errors_name_the_path() {
        let e = Config::from_value(&json!({"presets": [{"title": "x", "scale": 5}]})).unwrap_err();
        assert!(e.to_string().contains("presets[0].scale"), "{e}");
        let e = Config::from_value(&json!({"presets": [{"align": "left"}]})).unwrap_err();
        assert!(
            e.to_string().contains("presets[0]") && e.to_string().contains("title"),
            "{e}"
        );
        let e = Config::from_value(&json!({"presets": [{"title": "x", "nope": 1}]})).unwrap_err();
        assert!(e.to_string().contains("presets[0].nope"), "{e}");
        let e =
            Config::from_value(&json!({"presets": [{"title": "x", "presets": []}]})).unwrap_err();
        assert!(e.to_string().contains("presets[0].presets"), "{e}");
    }

    #[test]
    fn named_template_default() {
        assert_eq!(Config::default().named_template, "{text}");
        let c = Config::from_value(&json!({"namedTemplate": "{text}-{seq}"})).unwrap();
        assert_eq!(c.named_template, "{text}-{seq}");
    }

    #[test]
    fn padding_defaults_to_one_blank_line_above_and_below() {
        let c = Config::default();
        assert_eq!(
            c.padding,
            Padding {
                top: 1,
                bottom: 1,
                left: 0,
                right: 0
            }
        );
    }

    #[test]
    fn padding_number_sets_blank_lines_only() {
        let c = Config::from_value(&json!({"padding": 2})).unwrap();
        assert_eq!(
            c.padding,
            Padding {
                top: 2,
                bottom: 2,
                left: 0,
                right: 0
            }
        );
    }

    #[test]
    fn padding_object_overrides_only_what_it_names() {
        let c = Config::from_value(&json!({"padding": {"top": 0, "right": 12}})).unwrap();
        assert_eq!(
            c.padding,
            Padding {
                top: 0,
                bottom: 1,
                left: 0,
                right: 12
            }
        );
    }

    #[test]
    fn padding_rejects_bad_values() {
        for bad in [
            json!({"top": 99}),
            json!({"left": 5000}),
            json!({"diag": 1}),
            json!("x"),
            json!(-1),
            json!({"top": 1.5}),
            json!({"top": -1}),
        ] {
            let e = Config::from_value(&json!({"padding": bad.clone()})).unwrap_err();
            assert!(e.to_string().contains("padding"), "{bad}: {e}");
        }
    }

    #[test]
    fn presets_can_set_padding() {
        let c = Config::from_value(&json!({"presets": [{"title": "Roomy", "padding": {"top": 2, "bottom": 2, "left": 10, "right": 10}}]})).unwrap();
        let applied = c.with_preset(c.presets.last().unwrap());
        assert_eq!(
            applied.padding,
            Padding {
                top: 2,
                bottom: 2,
                left: 10,
                right: 10
            }
        );
    }

    #[test]
    fn align_null_turns_centering_off() {
        let c = Config::from_value(&json!({"align": null})).unwrap();
        assert_eq!(c.align, None);
    }

    #[test]
    fn plain_markdown_preset_exists_and_clears_alignment() {
        let c = Config::default();
        let p = c
            .presets
            .iter()
            .find(|p| p.title == "plain Markdown")
            .expect("preset");
        let applied = c.with_preset(p);
        assert_eq!((applied.align, applied.display_width), (None, None));
    }
}
