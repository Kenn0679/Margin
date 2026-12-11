use tauri::{Config, Manager, Runtime, WebviewUrl, WebviewWindowBuilder};

/// Shared Chromium / WebView2 command-line arguments applied to every window.
///
/// Setting `additional_browser_args` in Tauri replaces its default arguments, so the three
/// `ms*` features Tauri disables by default (`msWebOOUI`, `msPdfOOUI`, `msSmartScreenProtection`)
/// must stay included here. Every WebView2 window sharing the app's user data folder must pass
/// identical arguments or WebView2 creation fails.
pub const ADDITIONAL_BROWSER_ARGS: &str = "--renderer-process-limit=1 --js-flags=--max-old-space-size=32 --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,BackForwardCache,MediaRouter,OptimizationHints";

/// Applies `ADDITIONAL_BROWSER_ARGS` to every window declared in `tauri.conf.json` so
/// config-created windows (such as `island` and any added later) match dynamically built windows.
pub fn apply_to_config(config: &mut Config) {
    for window in &mut config.app.windows {
        window.additional_browser_args = Some(ADDITIONAL_BROWSER_ARGS.to_string());
    }
}

/// Constructs a `WebviewWindowBuilder` preconfigured with the shared `ADDITIONAL_BROWSER_ARGS`.
/// All dynamically created WebView2 windows (bars, widgets, and any later ones) must go through
/// this helper so their WebView2 environment options remain identical.
pub fn window_builder<'a, R: Runtime, M: Manager<R>>(
    manager: &'a M,
    label: impl Into<String>,
    url: WebviewUrl,
) -> WebviewWindowBuilder<'a, R, M> {
    WebviewWindowBuilder::new(manager, label, url)
        .additional_browser_args(ADDITIONAL_BROWSER_ARGS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn additional_browser_args_contains_required_flags_and_tauri_defaults() {
        assert_eq!(
            ADDITIONAL_BROWSER_ARGS,
            "--renderer-process-limit=1 --js-flags=--max-old-space-size=32 --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,BackForwardCache,MediaRouter,OptimizationHints"
        );

        let tokens: Vec<&str> = ADDITIONAL_BROWSER_ARGS.split_whitespace().collect();
        assert!(tokens.contains(&"--renderer-process-limit=1"));
        assert!(tokens.contains(&"--js-flags=--max-old-space-size=32"));

        let disabled = tokens
            .iter()
            .find_map(|t| t.strip_prefix("--disable-features="))
            .expect("missing --disable-features flag");
        let features: Vec<&str> = disabled.split(',').collect();
        for required in [
            "msWebOOUI",
            "msPdfOOUI",
            "msSmartScreenProtection",
            "Translate",
            "BackForwardCache",
            "MediaRouter",
            "OptimizationHints",
        ] {
            assert!(
                features.contains(&required),
                "missing disabled feature '{required}'"
            );
        }
    }

    #[test]
    fn apply_to_config_covers_every_tauri_conf_window_without_changing_url() {
        let mut config: Config =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("parse tauri.conf.json");
        assert!(
            config.app.windows.is_empty(),
            "tauri.conf.json must not declare a static web Island window"
        );

        // Simulate static windows with default or stale browser args and verify apply_to_config normalizes them.
        let mut w1: tauri::utils::config::WindowConfig = serde_json::from_value(serde_json::json!({
            "label": "synthetic-1",
            "url": "index.html?view=widgets&widget=clock"
        }))
        .expect("parse synthetic WindowConfig");
        w1.additional_browser_args = None;
        let mut w2 = w1.clone();
        w2.label = "synthetic-2".to_string();
        w2.additional_browser_args = Some("--some-other-arg".to_string());
        config.app.windows.push(w1);
        config.app.windows.push(w2);

        let urls_before: Vec<WebviewUrl> =
            config.app.windows.iter().map(|w| w.url.clone()).collect();

        apply_to_config(&mut config);

        for (win, expected_url) in config.app.windows.iter().zip(urls_before.iter()) {
            assert_eq!(
                win.additional_browser_args.as_deref(),
                Some(ADDITIONAL_BROWSER_ARGS),
                "window '{}' must use the shared browser args",
                win.label
            );
            assert_eq!(
                &win.url, expected_url,
                "window '{}' url/origin must remain unchanged",
                win.label
            );
        }
    }
}
