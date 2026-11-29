//! Built-in profiles, embedded from the repo's `profiles/` folder. Use them
//! with `extends = ["droidstate:<name>"]`.

macro_rules! builtin {
    ($($name:literal),* $(,)?) => {
        pub const ALL: &[(&str, &str)] = &[
            $(($name, include_str!(concat!("../profiles/", $name, ".toml")))),*
        ];
    };
}

builtin!(
    "fast-animations",
    "no-animations",
    "private-dns-quad9",
    "private-dns-cloudflare",
    "private-dns-adguard",
    "private-dns-mullvad",
    "facebook-preinstalls",
    "google-extras",
    "samsung-extras",
);

pub fn get(name: &str) -> Option<&'static str> {
    ALL.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// The `[profile] description` line of a built-in profile.
pub fn description(text: &str) -> String {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("description = "))
        .map(|d| d.trim_matches('"').to_string())
        .unwrap_or_default()
}
