//! The ranked authorization scope model.
//!
//! Reproduces `downtify/auth/core.py`: four ranks `public < client < user <
//! admin`, a caller holds exactly one scope, a route needs one, and access is
//! `held >= needed`. The route rule table is evaluated **in order, first match
//! wins** — the order is load-bearing (a public carve-out must precede the
//! broad `admin` block it sits inside), so it must not be reordered.

use std::sync::LazyLock;

use regex::Regex;

/// The scope a caller holds, or the scope a route requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// No credentials needed.
    Public = 0,
    /// A paired app, or a signed URL for one.
    Client = 1,
    /// A browser signed in as a normal user.
    User = 2,
    /// A browser signed in as an admin.
    Admin = 3,
}

impl Scope {
    /// The wire name (`public`, `client`, `user`, `admin`).
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Public => "public",
            Scope::Client => "client",
            Scope::User => "user",
            Scope::Admin => "admin",
        }
    }

    /// Parse a wire name back into a scope.
    pub fn parse(value: &str) -> Option<Scope> {
        match value {
            "public" => Some(Scope::Public),
            "client" => Some(Scope::Client),
            "user" => Some(Scope::User),
            "admin" => Some(Scope::Admin),
            _ => None,
        }
    }

    /// The numeric rank used for comparison.
    pub fn rank(self) -> u8 {
        self as u8
    }
}

/// Whether a principal holding `held` may use a route that needs `needed`.
///
/// An unknown `held` ranks lowest (0); an unknown `needed` is treated as the
/// highest rank (admin), matching the Python `_RANK.get` defaults.
pub fn allows(held: Scope, needed: Scope) -> bool {
    held.rank() >= needed.rank()
}

/// The cookie a signed-in browser carries.
pub const SESSION_COOKIE: &str = "downtify_session";
/// The prefix on a device token (`dtfy_<id>_<secret>`).
pub const TOKEN_PREFIX: &str = "dtfy_";
/// `WWW-Authenticate` realm used on a `401`.
pub const AUTH_REALM: &str = "Downtify";

const ALL: &[&str] = &["*"];
const READ: &[&str] = &["GET", "HEAD"];

/// One route rule: the methods it covers, the path pattern and the scope it
/// requires.
pub struct Rule {
    methods: &'static [&'static str],
    pattern: Regex,
    scope: Scope,
}

impl Rule {
    fn matches(&self, method: &str, path: &str) -> bool {
        (self.methods.contains(&"*") || self.methods.contains(&method))
            && self.pattern.is_match(path)
    }
}

macro_rules! rule {
    ($methods:expr, $pat:expr, $scope:expr) => {
        Rule {
            methods: $methods,
            pattern: Regex::new($pat).expect("rule regex compiles"),
            scope: $scope,
        }
    };
}

/// Where the rules apply; everything else is the web app itself and stays
/// public (the SPA shell, icons, the karaoke page).
pub const PROTECTED_PREFIXES: &[&str] = &[
    "/api/",
    "/downloads/",
    "/media/",
    "/tracks",
    "/list",
    "/playlists",
    "/lyrics",
    "/cover",
    "/playlist-cover",
    "/delete",
    "/docs",
    "/redoc",
    "/openapi.json",
    "/rest/",
];

/// The route rule table, evaluated in order with first-match-wins.
pub static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    use Scope::*;
    vec![
        // Public: an app checks an address, signs in or pairs.
        rule!(READ, r"^/api/health$", Public),
        rule!(READ, r"^/api/version$", Public),
        rule!(READ, r"^/api/server/info$", Public),
        rule!(READ, r"^/api/auth/status$", Public),
        rule!(READ, r"^/api/auth/oidc(/callback)?$", Public),
        rule!(&["POST"], r"^/api/auth/login$", Public),
        rule!(&["POST"], r"^/api/auth/logout$", Public),
        rule!(&["POST"], r"^/api/auth/pair$", Public),
        rule!(&["POST"], r"^/api/auth/token$", Public),
        rule!(&["GET", "POST", "DELETE"], r"^/api/doctor/ai/mcp$", Public),
        rule!(&["GET", "POST"], r"^/rest/[A-Za-z0-9]+(\.view)?$", Public),
        // A Subsonic app password: any signed-in browser, for its own account.
        rule!(ALL, r"^/api/auth/subsonic$", User),
        // Any signed-in user: their account, devices, pairing and a WS ticket.
        rule!(&["POST"], r"^/api/auth/ws-ticket$", Client),
        rule!(READ, r"^/api/me$", Client),
        rule!(READ, r"^/api/me/storage$", Client),
        rule!(ALL, r"^/api/me(/|$)", User),
        rule!(ALL, r"^/api/auth/(devices|pairing)(/|$)", User),
        rule!(&["DELETE"], r"^/(delete|delete/batch)$", User),
        rule!(ALL, r"^/api/library/playlist", User),
        rule!(ALL, r"^/api/library/saved-links$", User),
        rule!(READ, r"^/api/stats(/year)?$", User),
        rule!(&["POST", "DELETE"], r"^/api/stats/listens$", User),
        rule!(&["POST"], r"^/api/library/archive", User),
        rule!(READ, r"^/api/library/archive/", User),
        rule!(&["POST"], r"^/api/library/lyrics/offset$", User),
        rule!(&["DELETE"], r"^/api/queue", User),
        rule!(READ, r"^/api/queue/missing$", User),
        rule!(&["POST"], r"^/api/likes/clear$", User),
        rule!(&["POST"], r"^/api/download/csv$", User),
        rule!(&["POST"], r"^/api/playlist/m3u$", User),
        rule!(
            &["POST", "DELETE"],
            r"^/api/playlists/(incomplete|batches)",
            User
        ),
        rule!(&["DELETE"], r"^/api/discover/listens$", User),
        rule!(&["POST"], r"^/api/podcasts/subscribe$", User),
        rule!(&["PATCH", "DELETE"], r"^/api/podcasts/shows/\d+$", User),
        rule!(&["DELETE"], r"^/api/podcasts/episodes/\d+$", User),
        rule!(
            &["POST", "PATCH", "DELETE"],
            r"^/api/monitor/playlists",
            User
        ),
        rule!(READ, r"^/api/monitor/(stats|progress|provenance)$", User),
        rule!(
            READ,
            r"^/api/monitor/playlists/\d+/(tracks|releases|releases/tracks|cover)$",
            User
        ),
        rule!(READ, r"^/api/monitor/artist-suggestions(/resolve)?$", User),
        rule!(READ, r"^/api/monitor/wanted(/job)?$", User),
        rule!(
            &["POST"],
            r"^/api/monitor/wanted/(check-all|download-all|stop)$",
            User
        ),
        // Everyone's watches: admins only.
        rule!(READ, r"^/api/monitor/reconcile$", Admin),
        rule!(&["POST"], r"^/api/monitor/reconcile/(forget|clear)$", Admin),
        // Admin: signing everyone out, settings and credentials.
        rule!(ALL, r"^/api/auth/", Admin),
        rule!(ALL, r"^/api/server(/port)?$", Admin),
        rule!(ALL, r"^/api/settings", Admin),
        rule!(ALL, r"^/api/backups(/.*)?$", Admin),
        rule!(ALL, r"^/api/notifications(/.*)?$", Admin),
        rule!(READ, r"^/api/fs/dirs$", Admin),
        rule!(ALL, r"^/api/cookies(/check)?$", Admin),
        rule!(ALL, r"^/api/(slskd|navidrome|deemix)/test$", Admin),
        rule!(ALL, r"^/api/acoustid(/key|/test)?$", Admin),
        rule!(ALL, r"^/api/ytdlp(/check|/repair|/use|/restart)?$", Admin),
        rule!(ALL, r"^/api/slskd/misses$", Admin),
        rule!(ALL, r"^/api/proxy/test$", Admin),
        rule!(ALL, r"^/api/similar/test$", Admin),
        rule!(READ, r"^/api/library/summary$", Client),
        rule!(READ, r"^/api/library/loudness$", Client),
        rule!(ALL, r"^/api/library/loudness/", Admin),
        rule!(READ, r"^/api/library/(albums|artists)$", Client),
        rule!(READ, r"^/api/library/albums/complete$", Client),
        rule!(&["POST"], r"^/api/library/lookup$", Client),
        rule!(
            ALL,
            r"^/api/library/(upgrade|low-bitrate|reconcile|archive|replace|external|visibility|usage|compilation|youtube-upgrade|song-details)",
            Admin
        ),
        rule!(ALL, r"^/api/library/playlist", Admin),
        rule!(ALL, r"^/(delete|delete/batch)$", Admin),
        rule!(ALL, r"^/(docs|redoc|openapi\.json)", Admin),
        // Client: what a paired app does.
        rule!(ALL, r"^/api/v1/", Client),
        rule!(ALL, r"^/api/ws$", Client),
        rule!(
            READ,
            r"^/(tracks|list|playlists|lyrics|cover|playlist-cover)$",
            Client
        ),
        rule!(READ, r"^/(downloads|media)/", Client),
        rule!(READ, r"^/api/(songs|albums|artists)/search$", Client),
        rule!(READ, r"^/api/discover/chart$", Client),
        rule!(READ, r"^/api/finder/", Client),
        rule!(READ, r"^/api/similar/", Client),
        rule!(READ, r"^/api/artists/", Client),
        rule!(
            &["POST"],
            r"^/api/artists/(art/bulk|profile/ensure)$",
            Client
        ),
        rule!(
            READ,
            r"^/api/(song/url|url|url/resolve|preview|stream|buy)$",
            Client
        ),
        rule!(READ, r"^/api/stream/file$", Client),
        rule!(READ, r"^/api/music-video(/file|/poster)?$", Client),
        rule!(READ, r"^/api/music-videos$", Client),
        rule!(READ, r"^/api/music-video/(search|preview|song)$", Client),
        rule!(&["POST"], r"^/api/music-video/download$", Client),
        rule!(&["POST"], r"^/api/stream/prefetch$", Client),
        rule!(&["POST"], r"^/api/download/(url|batch|album)$", Client),
        rule!(READ, r"^/api/queue(/state)?$", Client),
        rule!(READ, r"^/api/playlists/(batches|incomplete)", Client),
        rule!(READ, r"^/api/likes$", Client),
        rule!(&["PUT"], r"^/api/likes$", Client),
        rule!(
            &["POST"],
            r"^/api/discover(/collections(/deezer|/spotify)?|/listens)?$",
            Client
        ),
        rule!(ALL, r"^/api/discover/blocked$", Client),
        rule!(READ, r"^/api/podcasts/", Client),
        rule!(
            &["POST"],
            r"^/api/podcasts/(resolve|episodes/\d+/download)$",
            Client
        ),
        rule!(&["PUT"], r"^/api/podcasts/episodes/\d+/playback$", Client),
        rule!(&["POST"], r"^/api/activity/playback$", Client),
        rule!(READ, r"^/api/playback/sessions$", Client),
        rule!(&["POST"], r"^/api/playback/transfer$", Client),
        rule!(&["POST"], r"^/api/playback/command$", Client),
        rule!(
            &["GET", "HEAD", "POST", "DELETE"],
            r"^/api/playback/sync$",
            Client
        ),
        rule!(
            &["POST"],
            r"^/api/playback/sync/(leave|lead|output)$",
            Client
        ),
        rule!(READ, r"^/api/monitor/playlists$", Client),
        rule!(READ, r"^/api/check_update$", Client),
        rule!(&["POST"], r"^/api/aurral/key$", Admin),
        rule!(READ, r"^/api/aurral(/.*)?$", Client),
        rule!(&["POST"], r"^/api/aurral/jobs$", Client),
        rule!(&["DELETE"], r"^/api/aurral/jobs/[^/]+$", Client),
        rule!(&["POST"], r"^/api/companion/(poll|result)$", Client),
        rule!(READ, r"^/api/companion/watches$", Client),
        rule!(
            READ,
            r"^/api/companion/agent/[A-Za-z0-9_-]{20,}/(extension\.zip|status)$",
            Public
        ),
        rule!(ALL, r"^/api/companion(/.*)?$", Admin),
        // Admin (after the client carve-outs above).
        rule!(
            &["POST", "PUT", "DELETE"],
            r"^/api/artists/(art|profile)",
            Admin
        ),
        rule!(&["POST"], r"^/api/download/csv$", Admin),
        rule!(&["POST"], r"^/api/playlist/m3u$", Admin),
        rule!(&["POST", "DELETE"], r"^/api/playlists/", Admin),
        rule!(&["DELETE"], r"^/api/queue", Admin),
        rule!(&["POST"], r"^/api/queue/(pause|resume)$", Admin),
        rule!(&["POST"], r"^/api/likes/clear$", Admin),
        rule!(&["DELETE"], r"^/api/discover/listens$", Admin),
        rule!(&["POST", "PATCH", "DELETE"], r"^/api/podcasts/", Admin),
        rule!(&["POST", "PATCH", "DELETE"], r"^/api/monitor/", Admin),
        rule!(ALL, r"^/api/(users|activity)(/|$)", Admin),
        rule!(ALL, r"^/api/maintenance(/|$)", Admin),
        rule!(ALL, r"^/api/covers(/|$)", Admin),
        rule!(ALL, r"^/api/diagnostics(/|$)", Admin),
    ]
});

/// The scope `method` on `path` needs: `public` outside the protected prefixes,
/// the matching rule's scope inside, and `admin` as the default when no rule
/// matches.
pub fn classify(method: &str, path: &str) -> Scope {
    if !PROTECTED_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return Scope::Public;
    }
    let method = method.to_ascii_uppercase();
    for rule in RULES.iter() {
        if rule.matches(&method, path) {
            return rule.scope;
        }
    }
    Scope::Admin
}

/// The explicit scope a route matched, or `None` when it only got the default —
/// for the test that keeps every route deliberately classified.
pub fn rule_for(method: &str, path: &str) -> Option<Scope> {
    let method = method.to_ascii_uppercase();
    RULES
        .iter()
        .find(|r| r.matches(&method, path))
        .map(|r| r.scope)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_compare() {
        assert!(allows(Scope::Admin, Scope::User));
        assert!(allows(Scope::User, Scope::User));
        assert!(!allows(Scope::Client, Scope::User));
        assert!(allows(Scope::Public, Scope::Public));
    }

    #[test]
    fn unprotected_paths_are_public() {
        assert_eq!(classify("GET", "/"), Scope::Public);
        assert_eq!(classify("GET", "/assets/app.js"), Scope::Public);
    }

    #[test]
    fn system_endpoints() {
        assert_eq!(classify("GET", "/api/health"), Scope::Public);
        assert_eq!(classify("GET", "/api/version"), Scope::Public);
        assert_eq!(classify("GET", "/api/check_update"), Scope::Client);
        assert_eq!(classify("GET", "/api/ws"), Scope::Client);
    }

    #[test]
    fn file_routes_need_client_or_user() {
        assert_eq!(classify("GET", "/list"), Scope::Client);
        assert_eq!(classify("GET", "/tracks"), Scope::Client);
        assert_eq!(classify("GET", "/playlists"), Scope::Client);
        assert_eq!(classify("GET", "/media/a/b.mp3"), Scope::Client);
        assert_eq!(classify("GET", "/cover"), Scope::Client);
        assert_eq!(classify("GET", "/lyrics"), Scope::Client);
        assert_eq!(classify("DELETE", "/delete"), Scope::User);
        assert_eq!(classify("POST", "/api/library/archive"), Scope::User);
    }

    #[test]
    fn first_match_wins_for_me_read() {
        // GET /api/me is client; everything else under /api/me is user.
        assert_eq!(classify("GET", "/api/me"), Scope::Client);
        assert_eq!(classify("POST", "/api/me/devices"), Scope::User);
    }

    #[test]
    fn unmatched_api_path_defaults_to_admin() {
        assert_eq!(classify("GET", "/api/totally-unknown"), Scope::Admin);
    }
}
