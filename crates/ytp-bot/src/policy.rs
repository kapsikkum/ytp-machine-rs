//! Who may use a bot, and which app role they speak as.
//!
//! Allow-lists are per platform. An allowed chat user is mapped to one or more
//! app roles from `ytp-auth`; a Discord member's role ids can pick specific
//! roles, and everyone else who is allowed gets the configured default role,
//! or the bot service user's roles when unset (`guest` only if neither is set).

use std::collections::{BTreeSet, HashMap, HashSet};

/// Matrix access: room ids the bot may answer in, user ids it may answer,
/// and admin user ids allowed to switch voices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatrixAccess {
    pub rooms: HashSet<String>,
    pub users: HashSet<String>,
    pub admins: HashSet<String>,
}

impl MatrixAccess {
    pub fn user_allowed(&self, user: &str) -> bool {
        if self.users.is_empty() {
            return true;
        }
        let server = user.split_once(':').map(|(_, s)| s).unwrap_or("");
        self.users.contains(user) || (!server.is_empty() && self.users.contains(&format!("*:{server}")))
    }

    pub fn room_allowed(&self, room: &str) -> bool {
        self.rooms.is_empty() || self.rooms.contains(room)
    }

    pub fn allowed(&self, user: &str, room: &str) -> bool {
        // With both lists set, either is enough: an allowed room is open to
        // everyone in it, and an allowed person may use the bot anywhere.
        if !self.rooms.is_empty() && !self.users.is_empty() {
            return self.rooms.contains(room) || self.user_allowed(user);
        }
        self.room_allowed(room) && self.user_allowed(user)
    }

    /// Whether `user` may switch the voice when `YTP_MATRIX_ADMINS` is configured.
    /// When `admins` is empty, anyone with permission may switch voices.
    pub fn is_admin(&self, user: &str) -> bool {
        if self.admins.is_empty() {
            return true;
        }
        let server = user.split_once(':').map(|(_, s)| s).unwrap_or("");
        self.admins.contains(user)
            || (!server.is_empty() && self.admins.contains(&format!("*:{server}")))
    }
}

/// Discord access: guilds, channels and users, plus role-id → app-role.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscordAccess {
    pub guilds: HashSet<String>,
    pub channels: HashSet<String>,
    pub users: HashSet<String>,
    /// Discord role id → app role name.
    pub roles: HashMap<String, String>,
    /// Optional default app role for Discord users with no mapped role.
    pub default_role: Option<String>,
}

fn non_empty_role(role: Option<&str>) -> Option<String> {
    role.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl DiscordAccess {
    /// With any list set, a match in any of them is enough. With none set the
    /// bot answers anyone who can see it.
    pub fn allowed(&self, user: &str, guild: Option<&str>, channel: &str) -> bool {
        if self.guilds.is_empty() && self.channels.is_empty() && self.users.is_empty() {
            return true;
        }
        self.users.contains(user)
            || self.guilds.contains(guild.unwrap_or(""))
            || self.channels.contains(channel)
    }

    /// The app roles a member's Discord role ids map to, or the configured
    /// default / fallback roles.
    pub fn roles_for(
        &self,
        role_ids: &[String],
        default_role: Option<&str>,
        fallback: &[String],
    ) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for id in role_ids {
            if let Some(role) = self.roles.get(id) {
                if seen.insert(role.clone()) {
                    out.push(role.clone());
                }
            }
        }
        if !out.is_empty() {
            return out;
        }
        if let Some(role) = non_empty_role(self.default_role.as_deref())
            .or_else(|| non_empty_role(default_role))
        {
            vec![role]
        } else if !fallback.is_empty() {
            fallback.to_vec()
        } else {
            vec!["guest".into()]
        }
    }
}

/// Everything the core needs to decide who someone is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotPolicy {
    pub default_role: Option<String>,
    pub matrix: MatrixAccess,
    pub discord: DiscordAccess,
}

impl BotPolicy {
    pub fn matrix_allowed(&self, user: &str, room: &str) -> bool {
        self.matrix.allowed(user, room)
    }

    pub fn matrix_voice_admin(&self, user: &str) -> bool {
        self.matrix.is_admin(user)
    }

    pub fn discord_allowed(&self, user: &str, guild: Option<&str>, channel: &str) -> bool {
        self.discord.allowed(user, guild, channel)
    }

    pub fn discord_roles(&self, role_ids: &[String], fallback: &[String]) -> Vec<String> {
        self.discord
            .roles_for(role_ids, self.default_role.as_deref(), fallback)
    }

    pub fn matrix_roles(&self, fallback: &[String]) -> Vec<String> {
        if let Some(role) = non_empty_role(self.default_role.as_deref()) {
            vec![role]
        } else if !fallback.is_empty() {
            fallback.to_vec()
        } else {
            vec!["guest".into()]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn matrix_lists() {
        let mut a = MatrixAccess::default();
        assert!(a.allowed("@me:example.org", "!room:example.org"));
        assert!(a.is_admin("@me:example.org"));

        a.rooms = set(&["!allowed:example.org"]);
        assert!(a.allowed("@anyone:example.org", "!allowed:example.org"));
        assert!(!a.allowed("@anyone:example.org", "!other:example.org"));

        a.users = set(&["@friend:example.org", "*:trusted.example"]);
        // either is enough when both are set
        assert!(a.allowed("@friend:example.org", "!other:example.org"));
        assert!(a.allowed("@someone:trusted.example", "!other:example.org"));
        assert!(a.allowed("@anyone:example.org", "!allowed:example.org"));
        assert!(!a.allowed("@stranger:elsewhere", "!other:example.org"));

        a.admins = set(&["@boss:example.org"]);
        assert!(a.is_admin("@boss:example.org"));
        assert!(!a.is_admin("@friend:example.org"));
    }

    #[test]
    fn discord_lists_and_roles() {
        let mut a = DiscordAccess::default();
        assert!(a.allowed("1", Some("9"), "7"));

        a.guilds = set(&["9"]);
        assert!(a.allowed("1", Some("9"), "7"));
        assert!(!a.allowed("1", Some("8"), "7"));

        a.channels = set(&["7"]);
        assert!(a.allowed("1", None, "7"));
        assert!(!a.allowed("1", None, "6"));

        a.users = set(&["1"]);
        assert!(a.allowed("1", None, "6"));
        assert!(!a.allowed("2", None, "6"));

        a.roles.insert("42".into(), "creator".into());
        a.roles.insert("43".into(), "editor".into());
        let fallback = vec!["creator".into()];
        assert_eq!(
            a.roles_for(&["42".into(), "43".into()], Some("guest"), &fallback),
            vec!["creator", "editor"]
        );
        assert_eq!(
            a.roles_for(&["99".into()], Some("guest"), &fallback),
            vec!["guest"]
        );
        assert_eq!(
            a.roles_for(&["99".into()], None, &fallback),
            vec!["creator"]
        );
        assert_eq!(
            a.roles_for(&["99".into()], Some("  "), &[]),
            vec!["guest"]
        );
    }

    #[test]
    fn unset_default_role_inherits_service_roles_and_discord_override_is_scoped() {
        let fallback = vec!["creator".to_string()];
        let mut policy = BotPolicy::default();
        assert_eq!(policy.matrix_roles(&fallback), vec!["creator"]);
        assert_eq!(policy.discord_roles(&[], &fallback), vec!["creator"]);
        assert_eq!(policy.matrix_roles(&[]), vec!["guest"]);
        assert_eq!(policy.discord_roles(&[], &[]), vec!["guest"]);

        policy.discord.default_role = Some("viewer".into());
        assert_eq!(policy.matrix_roles(&fallback), vec!["creator"]);
        assert_eq!(policy.discord_roles(&[], &fallback), vec!["viewer"]);

        policy.discord.roles.insert("42".into(), "admin".into());
        assert_eq!(
            policy.discord_roles(&["42".into()], &fallback),
            vec!["admin"]
        );
    }

    #[test]
    fn discord_dms_follow_the_same_allow_lists() {
        // `guild: None` is a bot DM, a group DM, or a guild the bot was not
        // installed into itself (user install). The same lists gate them:
        // a guilds-only list does not open DMs, a listed user may DM, and a
        // listed DM/group-DM channel id works like any other channel.
        let mut a = DiscordAccess::default();
        assert!(a.allowed("1", None, "5"));

        a.guilds = set(&["9"]);
        assert!(!a.allowed("1", None, "5"));
        assert!(a.allowed("1", Some("9"), "7"));

        a.users = set(&["1"]);
        assert!(a.allowed("1", None, "5"));
        assert!(!a.allowed("2", None, "5"));

        a.guilds.clear();
        a.users.clear();
        a.channels = set(&["5"]);
        assert!(a.allowed("2", None, "5"));
        assert!(!a.allowed("2", None, "6"));
    }
}
