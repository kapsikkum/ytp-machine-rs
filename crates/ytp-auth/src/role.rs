use serde::{Deserialize, Serialize};

use crate::Permission;
use Permission::*;

/// Existing SQLite role rows and older JSON payloads omit `max_media_bytes`, so
/// default them to 2 GiB (matching the built-in `editor` role).
fn default_max_media_bytes() -> u64 {
    2 << 30
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    pub max_concurrent_jobs: u32,
    pub max_render_seconds: u32,
    pub max_height: u32,
    pub requests_per_minute: u32,
    #[serde(default = "default_max_media_bytes")]
    pub max_media_bytes: u64,
}

impl Quota {
    /// The most generous of two quotas: a user with several roles gets the
    /// best limit each role offers.
    pub fn max(self, o: Quota) -> Quota {
        Quota {
            max_concurrent_jobs: self.max_concurrent_jobs.max(o.max_concurrent_jobs),
            max_render_seconds: self.max_render_seconds.max(o.max_render_seconds),
            max_height: self.max_height.max(o.max_height),
            requests_per_minute: self.requests_per_minute.max(o.requests_per_minute),
            max_media_bytes: self.max_media_bytes.max(o.max_media_bytes),
        }
    }

    pub const ZERO: Quota = Quota {
        max_concurrent_jobs: 0,
        max_render_seconds: 0,
        max_height: 0,
        requests_per_minute: 0,
        max_media_bytes: 0,
    };
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Role {
    pub name: String,
    pub builtin: bool,
    pub permissions: Vec<Permission>,
    pub quota: Quota,
}

pub const ADMIN: &str = "admin";
pub const EDITOR: &str = "editor";
pub const CREATOR: &str = "creator";
pub const GUEST: &str = "guest";

pub struct BuiltinRole {
    pub name: &'static str,
    pub permissions: &'static [Permission],
    pub quota: Quota,
}

const EDITOR_PERMS: &[Permission] = &[
    GenerateYtp,
    GenerateYtpmv,
    StudioUse,
    ProjectRead,
    ProjectWrite,
    ProjectShare,
    ExportRender,
    ExportHq,
    CorpusRead,
    CorpusEdit,
    CorpusInstall,
    MediaInstall,
    JobsViewAll,
    TokensCreate,
];

const CREATOR_PERMS: &[Permission] = &[
    GenerateYtp,
    GenerateYtpmv,
    StudioUse,
    ProjectRead,
    ProjectWrite,
    ExportRender,
    CorpusRead,
    TokensCreate,
];

const GUEST_PERMS: &[Permission] = &[GenerateYtp, ProjectRead, CorpusRead];

/// Built-in roles, seeded on startup. `admin` always holds every permission,
/// including ones added by later versions.
pub const BUILTIN_ROLES: &[BuiltinRole] = &[
    BuiltinRole {
        name: ADMIN,
        permissions: Permission::ALL,
        quota: Quota {
            max_concurrent_jobs: 8,
            max_render_seconds: 3600,
            max_height: 2160,
            requests_per_minute: 600,
            max_media_bytes: 10 << 30,
        },
    },
    BuiltinRole {
        name: EDITOR,
        permissions: EDITOR_PERMS,
        quota: Quota {
            max_concurrent_jobs: 4,
            max_render_seconds: 1200,
            max_height: 1080,
            requests_per_minute: 240,
            max_media_bytes: 2 << 30,
        },
    },
    BuiltinRole {
        name: CREATOR,
        permissions: CREATOR_PERMS,
        quota: Quota {
            max_concurrent_jobs: 2,
            max_render_seconds: 300,
            max_height: 720,
            requests_per_minute: 120,
            max_media_bytes: 512 << 20,
        },
    },
    BuiltinRole {
        name: GUEST,
        permissions: GUEST_PERMS,
        quota: Quota {
            max_concurrent_jobs: 1,
            max_render_seconds: 60,
            max_height: 480,
            requests_per_minute: 30,
            max_media_bytes: 0,
        },
    },
];

pub fn builtin(name: &str) -> Option<&'static BuiltinRole> {
    BUILTIN_ROLES.iter().find(|r| r.name == name)
}

/// Quota given to a custom role created without one.
pub const DEFAULT_QUOTA: Quota = BUILTIN_ROLES[2].quota;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_deserializes_missing_or_zero_max_media_bytes() {
        let legacy: Quota = serde_json::from_str(
            r#"{"max_concurrent_jobs":2,"max_render_seconds":300,"max_height":720,"requests_per_minute":120}"#,
        )
        .unwrap();
        assert_eq!(legacy.max_media_bytes, 2 << 30);

        let zero: Quota = serde_json::from_str(
            r#"{"max_concurrent_jobs":1,"max_render_seconds":60,"max_height":480,"requests_per_minute":30,"max_media_bytes":0}"#,
        )
        .unwrap();
        assert_eq!(zero.max_media_bytes, 0);
    }

    #[test]
    fn quota_max_picks_larger_media_quota() {
        let small = Quota {
            max_media_bytes: 512 << 20,
            ..Quota::ZERO
        };
        let large = Quota {
            max_media_bytes: 10 << 30,
            ..Quota::ZERO
        };
        assert_eq!(small.max(large).max_media_bytes, 10 << 30);
        assert_eq!(large.max(small).max_media_bytes, 10 << 30);
    }
}
