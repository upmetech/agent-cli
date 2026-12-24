use super::*;
#[derive(Default, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct DiscoveryConfig {
    pub mode: String,
    pub roles: Map<String, String>,
    pub applications: Map<String, Application>,
    pub postgres: Map<String, Database>,
    pub clients: Map<String, Map<String, String>>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Application {
    pub key: String,
    pub provider: String,
    pub database: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Database {
    pub database: String,
    pub schema: String,
    pub naming: String,
    #[serde(default)]
    pub route_prefix: String,
}

pub(super) fn validate(c: &DiscoveryConfig, repos: &[Repo]) -> Result<()> {
    let known = |k: &String| repos.iter().any(|r| &r.name == k);
    ensure!(
        c.mode == "auto"
            && c.roles
                .keys()
                .chain(c.applications.keys())
                .chain(c.postgres.keys())
                .chain(c.clients.keys())
                .all(known)
            && c.roles.values().all(|v| matches!(
                v.as_str(),
                "template" | "tooling" | "infrastructure" | "client"
            ))
            && c.applications
                .values()
                .all(|a| crate::config::name_ok(&a.key)
                    && known(&a.provider)
                    && a.database
                        .as_ref()
                        .is_none_or(|v| crate::config::name_ok(v)))
            && c.postgres.values().all(|p| p.naming == "default"
                && (p.route_prefix.is_empty() || p.route_prefix.starts_with('/'))
                && crate::config::name_ok(&p.database)
                && crate::config::name_ok(&p.schema))
            && c.clients.values().all(|m| m.values().all(known)),
        "invalid_profile"
    );
    Ok(())
}
