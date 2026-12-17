//! Bot configuration, all from the environment.
//!
//! ```text
//! YTP_BOT_USER            app account the bot speaks as (default "bot")
//! YTP_BOT_DEFAULT_ROLE    role for allowed users with no mapping (default: service user's roles)
//! YTP_BOT_PREFIX          command prefix when a platform names none (default "!ytp")
//! YTP_BOT_MV_MAX_SECONDS  longest song a chat command may make (default 120)
//! YTP_PUBLIC_URL          public base URL of the web app, for fallback links
//!                         when a video cannot be uploaded to chat
//!
//! YTP_MATRIX_BOT          1/0 to force on/off (otherwise credentials decide)
//! YTP_MATRIX_HOMESERVER   https://matrix.example.org
//! YTP_MATRIX_USER         @ytp:example.org
//! YTP_MATRIX_PASSWORD     ...or
//! YTP_MATRIX_TOKEN        an access token
//! YTP_MATRIX_ROOMS        comma-separated room ids the bot may answer in
//! YTP_MATRIX_USERS        comma-separated user ids (the @ may be left off;
//!                         *:example.org allows a whole server)
//! YTP_MATRIX_ADMINS       comma-separated MXIDs allowed to switch voices
//! YTP_MATRIX_COOLDOWN     seconds between one Matrix user's requests (default 20)
//! YTP_MATRIX_PREFIX       default !ytp
//! YTP_MATRIX_DEVICE_NAME  default "ytp-machine"
//!
//! YTP_DISCORD_BOT        1/0 to force on/off (otherwise the token decides)
//! YTP_DISCORD_TOKEN       bot token
//! YTP_DISCORD_GUILDS      comma-separated guild (server) ids
//! YTP_DISCORD_CHANNELS    comma-separated channel ids
//! YTP_DISCORD_USERS       comma-separated user ids
//! YTP_DISCORD_ROLES       role-id=app-role pairs, comma separated
//! YTP_DISCORD_DEFAULT_ROLE  overrides YTP_BOT_DEFAULT_ROLE for Discord
//! YTP_DISCORD_PREFIX      default !ytp
//! YTP_DISCORD_PREFIX_COMMANDS  also answer "!ytp ..." messages (needs the
//!                         Message Content intent)
//! YTP_DISCORD_MESSAGE_CONTENT  ask for the Message Content intent, so MIDI
//!                         files posted in a channel are remembered for
//!                         /ytp mv (implied by the prefix commands)
//! YTP_DISCORD_USER_INSTALL  register /ytp for user installs as well (default
//!                         on): usable in bot DMs, group DMs, and any server
//!                         the invoking user installed the app into. Needs
//!                         "User Install" enabled for the app in the Discord
//!                         developer portal.
//! ```

use std::collections::{HashMap, HashSet};

use crate::commands::DEFAULT_PREFIX;
use crate::policy::{BotPolicy, DiscordAccess, MatrixAccess};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatrixSettings {
    pub homeserver: String,
    pub user: String,
    pub password: String,
    pub token: String,
    pub device_name: String,
    pub prefix: String,
    pub rooms: HashSet<String>,
    pub users: HashSet<String>,
    /// Matrix user IDs allowed to run `voice <name>`. Empty means anyone with
    /// the app role permission may switch voices.
    pub admins: HashSet<String>,
    /// Seconds between heavy commands from one user (default 20).
    pub cooldown: u64,
    /// Public base URL of the web app for fallback links when video upload
    /// fails or exceeds the homeserver cap.
    pub public_url: String,
    /// Where a password login's session is kept, so a restart reuses the
    /// device. Set by the server (`<data>/matrix/session.json`).
    pub session_file: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordSettings {
    pub token: String,
    pub prefix: String,
    pub prefix_commands: bool,
    /// Ask Discord for the Message Content intent, which the bot needs to
    /// read `!ytp` messages and to remember MIDI files posted in a channel.
    /// It is a privileged intent: it must be switched on in the developer
    /// portal first or the gateway refuses the connection.
    pub message_content: bool,
    /// Register `/ytp` for user installs as well as guild installs, so it can
    /// be used in bot DMs, group DMs, and any server the invoker installed
    /// the app into themselves. Needs "User Install" enabled under
    /// Installation Contexts in the developer portal; registration falls
    /// back to guild installs plus bot DMs when the portal rejects it.
    pub user_install: bool,
    pub guilds: HashSet<String>,
    pub channels: HashSet<String>,
    pub users: HashSet<String>,
    pub roles: HashMap<String, String>,
    pub default_role: Option<String>,
}

impl Default for DiscordSettings {
    fn default() -> Self {
        Self {
            token: String::new(),
            prefix: String::new(),
            prefix_commands: false,
            message_content: false,
            // Unset means on, matching `YTP_DISCORD_USER_INSTALL`.
            user_install: true,
            guilds: HashSet::new(),
            channels: HashSet::new(),
            users: HashSet::new(),
            roles: HashMap::new(),
            default_role: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub service_user: String,
    pub default_role: Option<String>,
    pub prefix: String,
    pub mv_max_seconds: u64,
    pub public_url: String,
    pub matrix: Option<MatrixSettings>,
    pub discord: Option<DiscordSettings>,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn env_fallback(primary: &str, fallback: &str) -> Option<String> {
    env(primary).or_else(|| env(fallback))
}

pub fn truthy(v: &str) -> bool {
    matches!(
        v.trim().to_lowercase().as_str(),
        "1" | "yes" | "on" | "true" | "y"
    )
}

fn parse_csv(v: String) -> HashSet<String> {
    v.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

fn csv(name: &str) -> HashSet<String> {
    env(name).map(parse_csv).unwrap_or_default()
}

fn csv_fallback(primary: &str, fallback: &str) -> HashSet<String> {
    env_fallback(primary, fallback)
        .map(parse_csv)
        .unwrap_or_default()
}

/// A user list, forgiving the missing `@` everyone leaves off. `*:server` is a
/// wildcard and is left alone.
fn parse_matrix_users(items: HashSet<String>) -> HashSet<String> {
    items
        .into_iter()
        .map(|u| {
            if u.starts_with('@') || u.starts_with('*') {
                u
            } else {
                format!("@{u}")
            }
        })
        .collect()
}

fn matrix_users(name: &str) -> HashSet<String> {
    parse_matrix_users(csv(name))
}

fn matrix_users_fallback(primary: &str, fallback: &str) -> HashSet<String> {
    parse_matrix_users(csv_fallback(primary, fallback))
}

fn flag_or_credentials(var: &str, has_credentials: bool) -> bool {
    match env(var) {
        Some(v) => truthy(&v),
        None => has_credentials,
    }
}

fn sorted_csv(items: &HashSet<String>, empty: &str) -> String {
    if items.is_empty() {
        return empty.to_string();
    }
    let mut v: Vec<&str> = items.iter().map(String::as_str).collect();
    v.sort_unstable();
    v.join(", ")
}

impl Settings {
    pub fn from_env() -> Self {
        let prefix = env("YTP_BOT_PREFIX").unwrap_or_else(|| DEFAULT_PREFIX.to_string());
        let default_role = env("YTP_BOT_DEFAULT_ROLE");
        let public_url = env("YTP_PUBLIC_URL")
            .map(|u| u.trim_end_matches('/').to_string())
            .unwrap_or_default();

        let homeserver = env_fallback("YTP_MATRIX_HOMESERVER", "MATRIX_HOMESERVER").unwrap_or_default();
        let user = env_fallback("YTP_MATRIX_USER", "MATRIX_USER").unwrap_or_default();
        let password = env_fallback("YTP_MATRIX_PASSWORD", "MATRIX_PASSWORD").unwrap_or_default();
        let token = env_fallback("YTP_MATRIX_TOKEN", "MATRIX_ACCESS_TOKEN").unwrap_or_default();
        let has_matrix = !homeserver.is_empty() && !user.is_empty() && (!password.is_empty() || !token.is_empty());
        let cooldown = env("YTP_MATRIX_COOLDOWN")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| v.round() as u64)
            .unwrap_or(20);
        let matrix = if flag_or_credentials("YTP_MATRIX_BOT", has_matrix) && has_matrix {
            Some(MatrixSettings {
                homeserver: homeserver.trim_end_matches('/').to_string(),
                user,
                password,
                token,
                device_name: env("YTP_MATRIX_DEVICE_NAME").unwrap_or_else(|| "ytp-machine".into()),
                prefix: env("YTP_MATRIX_PREFIX").unwrap_or_else(|| prefix.clone()),
                rooms: csv_fallback("YTP_MATRIX_ROOMS", "MATRIX_ALLOWED_ROOMS"),
                users: matrix_users_fallback("YTP_MATRIX_USERS", "MATRIX_ALLOWED_USERS"),
                admins: matrix_users("YTP_MATRIX_ADMINS"),
                cooldown,
                public_url: public_url.clone(),
                session_file: None,
            })
        } else {
            None
        };

        let discord_token = env("YTP_DISCORD_TOKEN").unwrap_or_default();
        let discord = if flag_or_credentials("YTP_DISCORD_BOT", !discord_token.is_empty())
            && !discord_token.is_empty()
        {
            let prefix_commands = env("YTP_DISCORD_PREFIX_COMMANDS").is_some_and(|v| truthy(&v));
            Some(DiscordSettings {
                token: discord_token,
                prefix: env("YTP_DISCORD_PREFIX").unwrap_or_else(|| prefix.clone()),
                prefix_commands,
                message_content: prefix_commands
                    || env("YTP_DISCORD_MESSAGE_CONTENT").is_some_and(|v| truthy(&v)),
                user_install: env("YTP_DISCORD_USER_INSTALL")
                    .map(|v| truthy(&v))
                    .unwrap_or(true),
                guilds: csv("YTP_DISCORD_GUILDS"),
                channels: csv("YTP_DISCORD_CHANNELS"),
                users: csv("YTP_DISCORD_USERS"),
                roles: env("YTP_DISCORD_ROLES")
                    .map(|v| {
                        v.split(',')
                            .filter_map(|pair| pair.split_once('='))
                            .map(|(id, role)| (id.trim().to_string(), role.trim().to_string()))
                            .filter(|(id, role)| !id.is_empty() && !role.is_empty())
                            .collect()
                    })
                    .unwrap_or_default(),
                default_role: env("YTP_DISCORD_DEFAULT_ROLE"),
            })
        } else {
            None
        };

        Settings {
            service_user: env("YTP_BOT_USER").unwrap_or_else(|| "bot".into()),
            default_role,
            prefix,
            mv_max_seconds: env_fallback("YTP_BOT_MV_MAX_SECONDS", "MATRIX_MV_MAX_SECONDS")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(120)
                .max(1),
            public_url,
            matrix,
            discord,
        }
    }

    pub fn any_enabled(&self) -> bool {
        self.matrix.is_some() || self.discord.is_some()
    }

    pub fn policy(&self) -> BotPolicy {
        BotPolicy {
            default_role: self.default_role.clone(),
            matrix: self.matrix.as_ref().map(|m| MatrixAccess {
                rooms: m.rooms.clone(),
                users: m.users.clone(),
                admins: m.admins.clone(),
            }).unwrap_or_default(),
            discord: self.discord.as_ref().map(|d| DiscordAccess {
                guilds: d.guilds.clone(),
                channels: d.channels.clone(),
                users: d.users.clone(),
                roles: d.roles.clone(),
                default_role: d.default_role.clone(),
            }).unwrap_or_default(),
        }
    }

    /// Diagnostic lines for `bot check-config`: effective configuration,
    /// allow-lists, and any problems or warnings.
    pub fn check_config(&self) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push(format!(
            "service_user   {}",
            if self.service_user.is_empty() { "(unset)" } else { &self.service_user }
        ));
        lines.push(format!(
            "default_role   {}",
            self.default_role.as_deref().unwrap_or("(unset)")
        ));
        lines.push(format!(
            "prefix         {}",
            if self.prefix.is_empty() { DEFAULT_PREFIX } else { &self.prefix }
        ));
        lines.push(format!("mv_max_seconds {}s", self.mv_max_seconds));
        lines.push(format!(
            "public_url     {}",
            if self.public_url.is_empty() { "(unset)" } else { &self.public_url }
        ));
        if !self.public_url.is_empty()
            && !self.public_url.starts_with("http://")
            && !self.public_url.starts_with("https://")
        {
            lines.push("problem        YTP_PUBLIC_URL must start with http:// or https://".into());
        }

        match &self.matrix {
            Some(m) => {
                lines.push("matrix         enabled".into());
                lines.push(format!(
                    "homeserver     {}",
                    if m.homeserver.is_empty() { "(unset)" } else { &m.homeserver }
                ));
                lines.push(format!(
                    "user           {}",
                    if m.user.is_empty() { "(unset)" } else { &m.user }
                ));
                let has_session = m.session_file.as_ref().is_some_and(|p| p.exists());
                let login = if !m.token.is_empty() {
                    "token"
                } else if !m.password.is_empty() {
                    "password"
                } else if has_session {
                    "saved session"
                } else {
                    "(none)"
                };
                lines.push(format!("login          {login}"));
                if let Some(p) = &m.session_file {
                    lines.push(format!("session file   {}", p.display()));
                }
                lines.push(format!("matrix prefix  {}", m.prefix));
                lines.push(format!("rooms          {}", sorted_csv(&m.rooms, "any")));
                lines.push(format!("users          {}", sorted_csv(&m.users, "anyone")));
                lines.push(format!(
                    "admins         {}",
                    sorted_csv(&m.admins, "anyone may switch voice")
                ));
                lines.push(format!("cooldown       {}s", m.cooldown));

                if m.homeserver.is_empty() {
                    lines.push("problem        YTP_MATRIX_HOMESERVER is not set".into());
                } else if !m.homeserver.starts_with("http://") && !m.homeserver.starts_with("https://") {
                    lines.push("problem        YTP_MATRIX_HOMESERVER must start with http:// or https://".into());
                }
                if m.user.is_empty() {
                    lines.push("problem        YTP_MATRIX_USER is not set".into());
                } else if !m.user.starts_with('@') {
                    lines.push("warning        YTP_MATRIX_USER should look like @user:server".into());
                }
                if m.password.is_empty() && m.token.is_empty() && !has_session {
                    lines.push("problem        need YTP_MATRIX_PASSWORD or YTP_MATRIX_TOKEN (no saved session)".into());
                }
                if m.rooms.is_empty() && m.users.is_empty() {
                    lines.push("warning        no YTP_MATRIX_ROOMS or YTP_MATRIX_USERS allow-list; answering anyone".into());
                }
            }
            None => lines.push("matrix         disabled".into()),
        }

        match &self.discord {
            Some(d) => {
                lines.push("discord        enabled".into());
                lines.push(format!("discord prefix {}", d.prefix));
                lines.push(format!("prefix cmds    {}", d.prefix_commands));
                lines.push(format!("message intent {}", d.message_content));
                lines.push(format!("user install     {}", d.user_install));
                lines.push(format!("guilds         {}", sorted_csv(&d.guilds, "any")));
                lines.push(format!("channels       {}", sorted_csv(&d.channels, "any")));
                lines.push(format!("discord users  {}", sorted_csv(&d.users, "anyone")));
                let mut roles: Vec<String> = d.roles.iter().map(|(k, v)| format!("{k}={v}")).collect();
                roles.sort();
                lines.push(format!(
                    "role mappings  {}",
                    if roles.is_empty() { "(none)".into() } else { roles.join(", ") }
                ));
                if let Some(role) = d.default_role.as_deref().filter(|r| !r.is_empty()) {
                    lines.push(format!("discord role   {role}"));
                }
                if d.token.is_empty() {
                    lines.push("problem        YTP_DISCORD_TOKEN is not set".into());
                }
                if d.guilds.is_empty() && d.channels.is_empty() && d.users.is_empty() {
                    lines.push("warning        no Discord allow-list set; answering anyone who can see the bot".into());
                }
            }
            None => lines.push("discord        disabled".into()),
        }

        if !self.any_enabled() {
            lines.push("warning        no chat bots enabled (neither Matrix nor Discord configured)".into());
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_config_reports_disabled_and_matrix_fields() {
        let empty = Settings::default();
        let report = empty.check_config();
        assert!(report.iter().any(|l| l.contains("matrix") && l.contains("disabled")));
        assert!(report.iter().any(|l| l.contains("discord") && l.contains("disabled")));
        assert!(report.iter().any(|l| l.contains("no chat bots enabled")));

        let mut s = Settings {
            service_user: "bot".into(),
            default_role: Some("guest".into()),
            prefix: "!ytp".into(),
            mv_max_seconds: 120,
            public_url: "https://ytp.example.org".into(),
            matrix: Some(MatrixSettings {
                homeserver: "https://matrix.example.org".into(),
                user: "@ytp:example.org".into(),
                token: "secret".into(),
                device_name: "ytp-machine".into(),
                prefix: "!ytp".into(),
                admins: ["@alice:example.org".into()].into_iter().collect(),
                cooldown: 15,
                public_url: "https://ytp.example.org".into(),
                ..Default::default()
            }),
            discord: None,
        };
        let report = s.check_config();
        assert!(report.iter().any(|l| l.contains("public_url") && l.contains("https://ytp.example.org")));
        assert!(report.iter().any(|l| l.contains("admins") && l.contains("@alice:example.org")));
        assert!(report.iter().any(|l| l.contains("cooldown") && l.contains("15s")));
        assert!(!report.iter().any(|l| l.starts_with("problem")));

        s.public_url = "not-a-url".into();
        let report = s.check_config();
        assert!(report.iter().any(|l| l.starts_with("problem") && l.contains("YTP_PUBLIC_URL")));
    }

    #[test]
    fn discord_user_install_defaults_on_and_env_overrides() {
        for v in [
            "YTP_DISCORD_TOKEN",
            "YTP_DISCORD_USER_INSTALL",
            "YTP_BOT_DEFAULT_ROLE",
            "YTP_DISCORD_DEFAULT_ROLE",
        ] {
            std::env::remove_var(v);
        }
        assert!(DiscordSettings::default().user_install);

        std::env::set_var("YTP_DISCORD_TOKEN", "tok");
        let s = Settings::from_env();
        assert_eq!(s.default_role, None);
        let d = s.discord.unwrap();
        assert!(d.user_install);
        assert_eq!(d.default_role, None);

        // YTP_DISCORD_DEFAULT_ROLE must stay scoped to Discord and not clobber Matrix.
        std::env::set_var("YTP_DISCORD_DEFAULT_ROLE", "viewer");
        let s = Settings::from_env();
        assert_eq!(s.default_role, None);
        assert_eq!(s.discord.as_ref().unwrap().default_role.as_deref(), Some("viewer"));
        let policy = s.policy();
        assert_eq!(policy.default_role, None);
        assert_eq!(policy.discord.default_role.as_deref(), Some("viewer"));

        // Empty YTP_BOT_DEFAULT_ROLE stays None.
        std::env::set_var("YTP_BOT_DEFAULT_ROLE", "  ");
        assert_eq!(Settings::from_env().default_role, None);

        std::env::set_var("YTP_DISCORD_USER_INSTALL", "0");
        assert!(!Settings::from_env().discord.unwrap().user_install);

        std::env::set_var("YTP_DISCORD_USER_INSTALL", "1");
        assert!(Settings::from_env().discord.unwrap().user_install);

        for v in [
            "YTP_DISCORD_TOKEN",
            "YTP_DISCORD_USER_INSTALL",
            "YTP_BOT_DEFAULT_ROLE",
            "YTP_DISCORD_DEFAULT_ROLE",
        ] {
            std::env::remove_var(v);
        }
    }

    #[test]
    fn matrix_legacy_fallbacks_and_precedence() {
        let vars = [
            "YTP_MATRIX_BOT",
            "YTP_MATRIX_HOMESERVER",
            "MATRIX_HOMESERVER",
            "YTP_MATRIX_USER",
            "MATRIX_USER",
            "YTP_MATRIX_PASSWORD",
            "MATRIX_PASSWORD",
            "YTP_MATRIX_TOKEN",
            "MATRIX_ACCESS_TOKEN",
            "YTP_MATRIX_ROOMS",
            "MATRIX_ALLOWED_ROOMS",
            "YTP_MATRIX_USERS",
            "MATRIX_ALLOWED_USERS",
            "YTP_BOT_MV_MAX_SECONDS",
            "MATRIX_MV_MAX_SECONDS",
        ];
        for v in vars {
            std::env::remove_var(v);
        }

        std::env::set_var("MATRIX_HOMESERVER", "https://legacy.example.org/");
        std::env::set_var("MATRIX_USER", "@legacy:example.org");
        std::env::set_var("MATRIX_PASSWORD", "legacy-pass");
        std::env::set_var("MATRIX_ACCESS_TOKEN", "legacy-tok");
        std::env::set_var("MATRIX_ALLOWED_ROOMS", "!r1:example.org, !r2:example.org");
        std::env::set_var("MATRIX_ALLOWED_USERS", "alice:example.org, @bob:example.org");
        std::env::set_var("MATRIX_MV_MAX_SECONDS", "45");

        let s = Settings::from_env();
        assert_eq!(s.mv_max_seconds, 45);
        let m = s.matrix.expect("legacy MATRIX_* should enable matrix");
        assert_eq!(m.homeserver, "https://legacy.example.org");
        assert_eq!(m.user, "@legacy:example.org");
        assert_eq!(m.password, "legacy-pass");
        assert_eq!(m.token, "legacy-tok");
        assert_eq!(
            m.rooms,
            ["!r1:example.org", "!r2:example.org"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
        assert_eq!(
            m.users,
            ["@alice:example.org", "@bob:example.org"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );

        // Empty YTP_* still falls back; non-empty YTP_* overrides.
        std::env::set_var("YTP_MATRIX_HOMESERVER", "   ");
        std::env::set_var("YTP_MATRIX_USER", "@new:example.org");
        std::env::set_var("YTP_MATRIX_TOKEN", "new-tok");
        std::env::set_var("YTP_MATRIX_ROOMS", "!new:example.org");
        std::env::set_var("YTP_MATRIX_USERS", "*:example.org");
        std::env::set_var("YTP_BOT_MV_MAX_SECONDS", "90");

        let s2 = Settings::from_env();
        assert_eq!(s2.mv_max_seconds, 90);
        let m2 = s2.matrix.unwrap();
        assert_eq!(m2.homeserver, "https://legacy.example.org");
        assert_eq!(m2.user, "@new:example.org");
        assert_eq!(m2.password, "legacy-pass");
        assert_eq!(m2.token, "new-tok");
        assert_eq!(
            m2.rooms,
            ["!new:example.org"].into_iter().map(str::to_string).collect()
        );
        assert_eq!(
            m2.users,
            ["*:example.org"].into_iter().map(str::to_string).collect()
        );

        for v in vars {
            std::env::remove_var(v);
        }
    }
}
