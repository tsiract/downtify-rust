//! Shared application state handed to every handler.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use downtify_core::config;
use downtify_core::env::Paths;
use downtify_core::settings::Settings;
use downtify_db::Db;
use downtify_db::store::Stores;
use downtify_download::driver::YtDlpDriver;
use downtify_download::queue::QueueOptions;
use downtify_download::{DiskWatch, DownloadQueue, ProgressBus, QueuePause, SlotPool, Staging};
use downtify_library::metadata_cache::LibraryMetadataCache;
use downtify_library::track_index::TrackIndex;
use downtify_library::trash::{LibraryTrash, trash_from_env};
use downtify_library::upgrade::LibraryUpgradeRunner;
use downtify_library::video_posters::VideoPosters;
use downtify_library::visibility::LibraryVisibility;
use downtify_monitor::retry_backoff::Backoff;
use downtify_monitor::{ArtistCatalogue, MonitorStore, ReconcileLog};
use downtify_sources::cookie_refresh;
use downtify_sources::cookies::CookiesStore;
use downtify_sources::http::HttpClient;
use downtify_sources::slskd_outage::OutageWatch;

use crate::downloader::DownloadRunner;
use crate::downloads_service::JobRegistry;
use crate::identity::ServerIdentity;
use crate::media::archive::ArchiveStore;
use crate::music_video_save::MusicVideoSaver;
use crate::net;
use crate::now_playing::NowPlaying;
use crate::pairing::{PairingStore, RateLimiter, TicketStore};
use crate::playback_sync::PlaybackSync;
use crate::signing::UrlSigner;
use crate::stream::StreamCache;
use crate::sync::SyncGroups;
use crate::transcode::Transcoder;
use crate::ws::{Hub, JobProgressSink};

/// The state every route and middleware reads.
#[derive(Clone)]
pub struct AppState {
    /// The running product version (from the generated config).
    pub version: &'static str,
    /// The address the server bound to.
    pub listen_host: String,
    /// The port the server is listening on.
    pub listen_port: u16,
    /// What chose the listen port (`--port`, the variable's name, `settings` or
    /// `default`), for `Settings > Server`.
    pub listen_source: String,
    /// The two volumes plus the SPA bundle location.
    pub paths: Paths,
    /// The persistence handle (embedded SQLite by default, PostgreSQL optional).
    pub db: Db,
    /// The set of live `/api/ws` connections.
    pub hub: Hub,
    /// What each player is playing right now (`CAP-07`).
    pub now_playing: Arc<NowPlaying>,
    /// The active playback-sync groups of each user (`CAP-07`).
    pub sync_groups: Arc<SyncGroups>,
    /// The synchronized-playback service over `/api/ws` (`CAP-07`).
    pub playback_sync: Arc<PlaybackSync>,
    /// Served bytes, for the traffic counter.
    pub served_bytes: Arc<AtomicU64>,
    /// Prepared "download as ZIP" selections.
    pub archive: Arc<Mutex<ArchiveStore>>,
    /// The bounded on-disk cache of streamed online audio (`API-11`), shared by
    /// every stream request so concurrent plays of one track share a download.
    pub stream_cache: Option<Arc<StreamCache>>,
    /// The bounded on-disk cache of on-the-fly transcodes (`CAP-07`); `None`
    /// when not built, otherwise its `available()` says whether ffmpeg exists.
    pub transcoder: Option<Arc<Transcoder>>,
    /// The bounded on-disk cache of music-video previews (`API-05-10`); `None`
    /// when not built.
    pub video_preview_cache: Option<Arc<StreamCache>>,
    /// The poster/length cache of saved music videos (`API-05-07`/`08`).
    pub video_posters: Option<Arc<VideoPosters>>,
    /// Saves a song's hand-picked music video (`API-05-12`).
    pub music_video_saver: Option<Arc<MusicVideoSaver>>,
    /// Every store over the persistence handle.
    pub stores: Stores,
    /// The download queue and its bounded-concurrency worker (`CAP-03`).
    pub queue: Arc<DownloadQueue>,
    /// The queue's pause switch, for a route or a background loop to read.
    pub queue_pause: Arc<QueuePause>,
    /// Where a job's progress reports are pushed (`RULE-12`).
    pub progress: Arc<ProgressBus>,
    /// The in-memory queue rows every request reads (`state.download_jobs`).
    pub downloads: Arc<JobRegistry>,
    /// Watches the free space and pauses the queue before the disk is full
    /// (`FAIL-104`, `OPS-06`).
    pub disk: Arc<DiskWatch>,
    /// The slskd-outage pause owner (`FAIL-109`): the watch that trips after a
    /// run of failed searches and holds the queue, read by the pause owners
    /// ([`crate::downloads_service::paused_by_feature`]) and let go when an
    /// admin takes over.
    pub slskd_outage: Arc<OutageWatch>,
    /// The playlist monitor's watches and download records (`RG-STEP-08`).
    pub monitor: Arc<MonitorStore>,
    /// What each artist watch has released, from its last check.
    pub catalogue: Arc<ArtistCatalogue>,
    /// What the hourly reconcile sweep forgot lately, and a sweep it held back.
    pub reconcile_log: Arc<ReconcileLog>,
    /// When the monitor's failing-song waits last started over (`FAIL-205` …
    /// `FAIL-208`): shared by the sweep's engine and the monitor routes, so a
    /// version change or a **Check now** resets every wait in one place.
    pub backoff: Arc<Backoff>,
    /// What admins hide from the other users' view of the library (`CAP-06`,
    /// `RULE-20`).
    pub visibility: Arc<LibraryVisibility>,
    /// The Spotify track id → library file index (`DATA-01`), so a moved file
    /// keeps its identity across a folder move (`CAP-06`).
    pub track_index: TrackIndex,
    /// What each stored file's tags say (`DATA-02`), read by the library tools
    /// (the upgrade's album lookup, the song details). A thin wrapper over the
    /// library database group, so it is built here and shared.
    pub metadata_cache: LibraryMetadataCache,
    /// The in-place library upgrade runner (`API-08-08`…`-16`). `None` until
    /// `routes::library_tools::configure` builds it during start-up, so the
    /// upgrade routes answer `500 'Library upgrade not ready'` before then.
    pub upgrade_runner: Option<Arc<LibraryUpgradeRunner>>,
    /// The recoverable music trash (`API-21`): the journal, the covered roots
    /// and the embedded worker. `None` unless `DOWNTIFY_TRASH` (or
    /// `DOWNTIFY_TRASH_CONFIG`) turned it on; the trash routes answer `503
    /// trash_not_configured` while it is absent.
    pub library_trash: Option<Arc<LibraryTrash>>,
    /// Whether `DOWNTIFY_DISABLE_AUTH` turned sign-in off.
    pub auth_disabled: bool,
    /// Signs (and verifies) URLs a player can fetch without a header.
    pub signer: Arc<UrlSigner>,
    /// Single-use, short-lived WebSocket tickets.
    pub tickets: Arc<TicketStore>,
    /// Pairing sessions waiting for an app.
    pub pairing: Arc<PairingStore>,
    /// The proxies whose forwarded headers are believed.
    pub trusted_proxies: Vec<net::Network>,
    /// This server's id and name (`<data>/server.json`).
    pub identity: Arc<ServerIdentity>,
    /// The persisted settings (`<data>/settings.json`).
    pub settings: Arc<Settings>,
    /// The uploaded YouTube `cookies.txt` (`API-16`): validated and stored by
    /// the settings page, kept alive by the cookie keep-alive, and read by
    /// yt-dlp and the YouTube Music lookups. `None` until start-up builds it,
    /// which is the `503` the cookie routes answer.
    pub cookies_store: Option<CookiesStore>,
    /// Failed sign-ins per address.
    pub login_limiter: Arc<RateLimiter>,
    /// Failed pairing attempts per address.
    pub pair_limiter: Arc<RateLimiter>,
    /// Failed Subsonic sign-ins per address (`subsonic.py:_limiter`, 20/300 s).
    pub subsonic_limiter: Arc<RateLimiter>,
}

impl AppState {
    /// Build the state from a resolved configuration and persistence handle.
    pub fn new(paths: Paths, db: Db) -> Self {
        let data_dir = paths.database_dir.clone();
        let hub = Hub::new();
        let now_playing = Arc::new(NowPlaying::new());
        let sync_groups = Arc::new(SyncGroups::new(Arc::clone(&now_playing)));
        let playback_sync = Arc::new(PlaybackSync::new(
            Arc::clone(&now_playing),
            Arc::clone(&sync_groups),
            hub.clone(),
        ));

        // The download pipeline: the switch, the slot pool, the progress fan-out
        // (over the live channel), the runner and the database-backed queue.
        let stores = Stores::new(db.clone());
        let settings = Arc::new(Settings::load(&data_dir));
        let pause = Arc::new(QueuePause::new());
        let pool = Arc::new(SlotPool::new(Arc::clone(&settings), Arc::clone(&pause)));
        let downloads = Arc::new(JobRegistry::new());
        let progress = Arc::new(ProgressBus::with_sink(Arc::new(JobProgressSink::new(
            hub.clone(),
            Arc::clone(&downloads),
        ))));
        // The monitor store owns the download policy (`CAP-11`); the runner
        // needs it before it is built, so the store is created first.
        let monitor = Arc::new(MonitorStore::new(db.clone()));
        // The recoverable music trash (`API-21`): built only when configured
        // (`DOWNTIFY_TRASH` or `DOWNTIFY_TRASH_CONFIG`). A bad config disables
        // it rather than aborting boot — the routes then answer `503`. The
        // runner reads it as an exclusion before any download.
        let library_trash = match trash_from_env(&paths.download_dir, db.clone(), |key| {
            std::env::var(key).ok()
        }) {
            Ok(value) => value.map(Arc::new),
            Err(err) => {
                tracing::warn!(error = %err, "invalid trash configuration; trash disabled");
                None
            }
        };
        let runner = Arc::new(
            DownloadRunner::new(
                Arc::new(HttpClient::new()),
                Arc::new(YtDlpDriver::new()),
                Arc::clone(&settings),
                paths.clone(),
            )
            .with_policy(monitor.download_policy().clone())
            .with_trash(library_trash.clone())
            .with_compilation_marks(stores.compilation_marks.clone()),
        );
        let auth_disabled = crate::auth::auth_disabled_from_env();
        // The queue asks this guard before every job starts, so a quota that
        // filled up while a batch waited still refuses it (`SEC-AUTH-11a`).
        let quota_guard = Arc::new(crate::quota::StoreQuotaGuard::new(
            crate::quota::QuotaContext::new(
                stores.clone(),
                paths.download_dir.clone(),
                auth_disabled,
            ),
        ));
        let queue = Arc::new(
            DownloadQueue::new(
                stores.queue.clone(),
                stores.downloads.clone(),
                Arc::clone(&pause),
                pool,
                Arc::clone(&progress),
                QueueOptions {
                    library_root: Some(paths.download_dir.clone()),
                    staging: Staging::new(paths.ytdlp_dir.clone()),
                    after_resume: 0.0,
                },
                runner,
            )
            .with_quota_guard(quota_guard),
        );
        // A drain means the last download of a paused queue just ended, so
        // everyone learns the new state (`queue_pause.on_drained`).
        {
            let hub = hub.clone();
            let queue = Arc::clone(&queue);
            pause.set_on_drained(Some(Arc::new(move || {
                hub.send_all(&crate::ws::queue_state_frame(&queue.status()));
            })));
        }
        let disk = Arc::new(DiskWatch::new(
            vec![paths.download_dir.clone(), paths.database_dir.clone()],
            Arc::clone(&settings),
        ));
        // The slskd-outage pause owner: the watch the sources' search failures
        // feed, so the queue can be held while slskd is unreachable.
        let slskd_outage = Arc::new(OutageWatch::new());
        // Music videos: the preview cache, the poster cache and the saver. The
        // saver gets its own yt-dlp transport (the queue took the first one).
        let video_posters = Arc::new(VideoPosters::new(data_dir.join("video_posters")));
        let music_video_saver = Arc::new(MusicVideoSaver::new(
            stores.music_videos.clone(),
            Arc::clone(&settings),
            Arc::new(YtDlpDriver::new()),
        ));

        // The uploaded YouTube cookies.txt lives beside settings.json so it
        // survives a container update (`web/app.py`). Binding it registers the
        // store process-wide, so yt-dlp and the YouTube Music lookups read the
        // same file the settings page manages (`cookie_refresh.bind_store`).
        let cookies_store = CookiesStore::new(data_dir.join("cookies.txt"));
        cookie_refresh::bind_store(Some(cookies_store.clone()));

        AppState {
            version: config::app::VERSION,
            listen_host: config::server::DEFAULT_HOST.to_string(),
            listen_port: config::server::DEFAULT_PORT,
            listen_source: "default".to_string(),
            paths,
            db: db.clone(),
            hub,
            now_playing,
            sync_groups,
            playback_sync,
            served_bytes: Arc::new(AtomicU64::new(0)),
            archive: Arc::new(Mutex::new(ArchiveStore::new())),
            stream_cache: Some(Arc::new(crate::stream::stream_cache_from_env(&data_dir))),
            transcoder: Some(Arc::new(crate::transcode::transcoder_from_env(&data_dir))),
            video_preview_cache: Some(Arc::new(crate::stream::video_preview_cache_from_env(
                &data_dir,
            ))),
            video_posters: Some(video_posters),
            music_video_saver: Some(music_video_saver),
            stores,
            queue,
            queue_pause: pause,
            progress,
            downloads,
            disk,
            slskd_outage,
            monitor,
            catalogue: Arc::new(ArtistCatalogue::new(db.clone())),
            reconcile_log: Arc::new(ReconcileLog::new()),
            backoff: Arc::new(Backoff::new()),
            visibility: Arc::new(LibraryVisibility::new(db.clone())),
            track_index: TrackIndex::new(db.clone()),
            metadata_cache: LibraryMetadataCache::new(db.clone()),
            upgrade_runner: None,
            library_trash,
            auth_disabled,
            signer: Arc::new(UrlSigner::new(&data_dir.join(".auth_secret"))),
            tickets: Arc::new(TicketStore::new()),
            pairing: Arc::new(PairingStore::new()),
            trusted_proxies: net::trusted_proxies_from_env(),
            identity: Arc::new(ServerIdentity::new(&data_dir)),
            settings,
            cookies_store: Some(cookies_store),
            login_limiter: Arc::new(RateLimiter::new(10, Duration::from_secs(300))),
            pair_limiter: Arc::new(RateLimiter::new(10, Duration::from_secs(300))),
            subsonic_limiter: Arc::new(RateLimiter::new(20, Duration::from_secs(300))),
        }
    }

    /// Record `n` served bytes.
    pub fn add_served_bytes(&self, n: u64) {
        self.served_bytes
            .fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }

    /// The total bytes served since start.
    pub fn served_bytes(&self) -> u64 {
        self.served_bytes.load(std::sync::atomic::Ordering::Relaxed)
    }
}
