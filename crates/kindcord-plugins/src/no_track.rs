//! Blocks Discord analytics (telemetry) requests locally.
//!
//! This is not a port of a Vencord plugin: Vencord does not block telemetry.
//! It is a pure network plugin for KindCord. The proxy answers Discord's
//! analytics endpoints (`/api/vN/science`, `/api/vN/metrics`, including any
//! sub-path) with `204 No Content` and never forwards them upstream.

use kindcord_core::{Plugin, PluginEnv, PluginMeta, RestRequest, Verdict};

/// NoTrack plugin.
pub struct NoTrack;

impl Plugin for NoTrack {
    fn meta(&self) -> PluginMeta {
        let mut meta = PluginMeta::new(
            "NoTrack",
            "Blocks Discord telemetry requests (/science, /metrics) with a local 204",
        );
        meta.authors = &["KindCord contributors"];
        meta.tags = &["Privacy"];
        meta
    }

    fn on_rest_request(&self, _env: &PluginEnv, req: &mut RestRequest) -> Verdict {
        let Some(segments) = req.api_segments() else {
            return Verdict::Pass;
        };
        match segments.first() {
            Some(&"science") | Some(&"metrics") => Verdict::Drop {
                status: 204,
                body: None,
            },
            _ => Verdict::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> PluginEnv {
        PluginEnv {
            name: "NoTrack".into(),
            settings: Default::default(),
            data_dir: Default::default(),
        }
    }

    fn req(method: &str, path: &str) -> RestRequest {
        RestRequest {
            method: method.into(),
            host: "discord.com".into(),
            path: path.into(),
            query: None,
            content_type: Some("application/json".into()),
            body: Some(b"{}".to_vec()),
        }
    }

    #[test]
    fn drops_science_and_metrics_endpoints() {
        let plugin = NoTrack;
        for path in [
            "/api/v9/science",
            "/api/v10/science/events",
            "/api/v9/metrics",
            "/api/v9/metrics/foo/bar",
        ] {
            for method in ["POST", "GET"] {
                let mut request = req(method, path);
                assert_eq!(
                    plugin.on_rest_request(&env(), &mut request),
                    Verdict::Drop {
                        status: 204,
                        body: None
                    },
                    "{method} {path}"
                );
            }
        }
    }

    #[test]
    fn leaves_other_endpoints_alone() {
        let plugin = NoTrack;
        for path in [
            "/api/v9/channels/1/messages",
            "/api/v9/gateway",
            "/api/v9/science-fiction",
            "/science",
            "/api/v9/track",
        ] {
            let mut request = req("POST", path);
            assert_eq!(
                plugin.on_rest_request(&env(), &mut request),
                Verdict::Pass,
                "{path}"
            );
        }
    }
}
