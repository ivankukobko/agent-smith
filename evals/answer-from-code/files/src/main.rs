use std::env;

const DEFAULT_PORT: u16 = 8080;

fn config_file(profile: &str) -> String {
    format!("config/{profile}.toml")
}

fn main() {
    let profile = env::var("PROFILE").unwrap_or_else(|_| "development".into());
    let path = config_file(&profile);
    let port = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|l| l.strip_prefix("listen_port = "))
                .and_then(|p| p.trim().parse().ok())
        })
        .unwrap_or(DEFAULT_PORT);
    println!("listening on {port} ({path})");
}
