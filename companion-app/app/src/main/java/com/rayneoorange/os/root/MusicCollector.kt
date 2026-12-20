package com.rayneoorange.os.root

import android.content.Context
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.PlaybackState
import android.os.SystemClock
import android.view.KeyEvent
import com.rayneoorange.os.ble.GlassesBleClient
import com.rayneoorange.os.notify.CapturedNotification
import com.rayneoorange.os.notify.NotificationBridge
import com.rayneoorange.os.protocol.OrangeProtocol
import com.rayneoorange.os.state.OrangeSettingsStore
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder
import kotlin.math.roundToInt

/**
 * Music & karaoke syllable-lyric collector + bidirectional Glasses MusicControl executor.
 *
 * Acquisition priority (fully non-blocking; `MusicMeta` is ALWAYS pushed instantaneously):
 * 1. **ArtSeek Root live extraction** (auto-connects via `artSeekClient.ensureConnected()`):
 *    - Primary for QQ Music: single-shot heap read of live-verified `com.lyricengine.base.k`
 *      in `com.tencent.qqmusic:QQPlayerService` (works even when screen is off or UI is backgrounded!)
 *      and `com.tencent.qqmusic` (`com.lyricengine.base.k` / `com.lyricengine.ui.base.f`), yielding the
 *      ENTIRE track's studio QRC per-character millisecond syllable timings in ~0.2–0.4s with ZERO network!
 *    - Secondary for QQ Music & NetEase Cloud Music: live view-tree extraction (`tree(maxDepth = 18)`)
 *      with screen-off DecorView handling + targeted lyric controller scan.
 * 2. **Fast Domestic Online LRC fallback** (parallel non-blocking coroutine, tight 2.5s timeout):
 *    - NetEase Cloud Music public LRC API -> QQ Music public LRC API -> `lrclib.net` last resort,
 *      cached in memory by `title||artist` so re-opening is instant (0ms).
 * 3. **Instant Notification / Status-Bar / MediaSession Lyric fallback** so lyrics appear immediately
 *    even before ArtSeek or online LRC completes.
 * 4. **Bidirectional Glasses `MusicControl`** (`TogglePlay`, `Next`, `Prev`, `VolumeDelta`) +
 *    built-in 3-track syllable-timed Demo Stream (`晴天`, `富士山下`, `兰亭序`).
 */
class MusicCollector(
    private val context: Context,
    private val bleClient: GlassesBleClient,
    private val artSeekClient: ArtSeekClient,
    private val settingsStore: OrangeSettingsStore,
    private val scope: CoroutineScope,
    private val onLog: (String) -> Unit = {},
) {
    private val audioManager = context.getSystemService(AudioManager::class.java)

    private val _liveActive = MutableStateFlow(false)
    val liveActive: StateFlow<Boolean> = _liveActive.asStateFlow()

    private val _demoActive = MutableStateFlow(false)
    val demoActive: StateFlow<Boolean> = _demoActive.asStateFlow()

    private val _currentMeta = MutableStateFlow<OrangeProtocol.MusicMeta?>(null)
    val currentMeta: StateFlow<OrangeProtocol.MusicMeta?> = _currentMeta.asStateFlow()

    private val _currentLyricText = MutableStateFlow("")
    val currentLyricText: StateFlow<String> = _currentLyricText.asStateFlow()

    private val _lyricsSource = MutableStateFlow(SOURCE_IDLE)
    val lyricsSource: StateFlow<String> = _lyricsSource.asStateFlow()

    private var liveJob: Job? = null
    private var demoJob: Job? = null
    private var artSeekTrackJob: Job? = null
    private var lrcFetchJob: Job? = null
    @Volatile private var forceResync: Boolean = false
    @Volatile private var fetchedTrackLyrics: CachedTrackLyrics? = null
    @Volatile private var demoPaused: Boolean = false
    @Volatile private var demoTrackIndex: Int = 0
    @Volatile private var demoLineIndex: Int = 0

    private data class CachedTrackLyrics(
        val trackKey: String,
        val source: String,
        val lines: List<OrangeProtocol.MusicLyricLine>,
    )

    private val lrcCacheLock = Any()
    private val lrcCache = object : LinkedHashMap<String, CachedTrackLyrics>(
        LRC_CACHE_MAX_ENTRIES + 8,
        0.75f,
        true,
    ) {
        override fun removeEldestEntry(
            eldest: MutableMap.MutableEntry<String, CachedTrackLyrics>?,
        ): Boolean = size > LRC_CACHE_MAX_ENTRIES
    }

    init {
        scope.launch(Dispatchers.IO) {
            bleClient.musicControlEvents.collect { ctrl ->
                handleIncomingMusicControl(ctrl)
            }
        }
    }

    fun currentVolumePct(): Int {
        val max = audioManager.getStreamMaxVolume(AudioManager.STREAM_MUSIC).coerceAtLeast(1)
        val cur = audioManager.getStreamVolume(AudioManager.STREAM_MUSIC)
        return ((cur * 100f) / max).toInt().coerceIn(0, 100)
    }

    fun isSystemMusicPlaying(): Boolean = audioManager.isMusicActive

    fun requestImmediateResync() {
        forceResync = true
    }

    /**
     * Strict active music/lyric screen check for Ear-Touch Handoff:
     * Returns `true` ONLY when [foregroundPackage] is a supported music app AND the user is
     * actively on its player / lyric screen (explicit player/lyric Activity OR ArtSeek detects
     * full-screen player/lyric views — NOT home/search/playlist feeds, and NEVER when music is
     * only playing in the background while WeChat/Desktop is in foreground).
     */
    suspend fun isOnLyricOrPlayerScreen(
        foregroundPackage: String?,
        foregroundActivity: String?,
    ): Boolean {
        if (!isSupportedMusicPackage(foregroundPackage)) return false
        val pkg = foregroundPackage!!
        if (isPlayerOrLyricActivityName(pkg, foregroundActivity)) return true
        if (isExplicitNonPlayerActivityName(foregroundActivity)) return false

        var artTopAct: ArtSeekTopActivity? = null
        var artTreeHasPlayerOrLyric = false
        if (settingsStore.state.value.artSeekMusicHookEnabled && artSeekClient.ensureConnected()) {
            artTopAct = artSeekClient.queryTopActivity(pkg)
            if (artTopAct != null && artTopAct.resumed && isPlayerOrLyricActivityName(pkg, artTopAct.className)) {
                return true
            }
            val treeJson = artSeekClient.tree(pkg, maxDepth = MUSIC_TREE_MAX_DEPTH).getOrNull()
            if (treeJson != null) {
                artTreeHasPlayerOrLyric = isPlayerOrLyricViewTree(treeJson)
            }
        }

        return evaluateOnLyricOrPlayerScreen(
            foregroundPackage = pkg,
            foregroundActivity = foregroundActivity,
            artSeekTopActivity = artTopAct,
            artSeekTreeHasPlayerOrLyric = artTreeHasPlayerOrLyric,
        )
    }

    fun startLiveCollection() {
        stopDemoStream(sendClear = false)
        if (_liveActive.value) {
            forceResync = true
            return
        }
        _liveActive.value = true
        onLog("[Music] 启动实时媒体与三层歌词采集 (ArtSeek QRC 优先 / 国内极速 LRC / 通知栏)")

        liveJob = scope.launch(Dispatchers.IO) {
            var currentTrackKey = ""
            var hadLiveTrack = false
            var noTrackSinceMs = 0L
            var lastSentPlaying: Boolean? = null
            var lastSentVolume = -1
            var lastMetaSentMs = 0L

            var artSeekLiveLineSeq = 0
            var lastArtSeekLine = ""
            var lastArtSeekTreePollMs = 0L
            var notifLyricSeq = 0
            var lastNotifLyric = ""

            var syncedPushedTrackKey = ""
            var syncedPushedSource = ""
            var syncedWindowStart = -1
            var syncedWindowEnd = -1

            while (isActive && _liveActive.value) {
                val now = System.currentTimeMillis()
                val controller = NotificationBridge.getActiveMediaController(context)
                val meta = controller?.metadata
                val pb = controller?.playbackState
                val pkg = controller?.packageName.orEmpty()

                val title = meta?.getString(MediaMetadata.METADATA_KEY_TITLE).orEmpty().trim()
                val artist = (meta?.getString(MediaMetadata.METADATA_KEY_ARTIST)
                    ?: meta?.getString(MediaMetadata.METADATA_KEY_ALBUM_ARTIST)
                    ?: "").trim()
                val album = meta?.getString(MediaMetadata.METADATA_KEY_ALBUM).orEmpty().trim()
                val mediaSubtitle = meta?.getString(MediaMetadata.METADATA_KEY_DISPLAY_SUBTITLE).orEmpty().trim()
                val durationMs = (meta?.getLong(MediaMetadata.METADATA_KEY_DURATION) ?: 0L).coerceAtLeast(0L)
                val positionMs = computeLivePositionMs(pb)
                val pbState = pb?.state ?: PlaybackState.STATE_NONE
                val playing = pbState == PlaybackState.STATE_PLAYING || pbState == PlaybackState.STATE_BUFFERING
                val isStopped = pbState == PlaybackState.STATE_STOPPED || pbState == PlaybackState.STATE_NONE

                if (title.isNotBlank() && !isStopped) {
                    noTrackSinceMs = 0L
                    hadLiveTrack = true

                    val trackKey = buildTrackCacheKey(title, artist)
                    val isNewTrack = trackKey != currentTrackKey
                    val shouldResync = forceResync
                    if (isNewTrack || shouldResync) {
                        forceResync = false
                        currentTrackKey = trackKey
                        syncedPushedTrackKey = ""
                        syncedPushedSource = ""
                        syncedWindowStart = -1
                        syncedWindowEnd = -1
                        lastMetaSentMs = 0L
                        lastSentPlaying = null
                        lastArtSeekLine = ""
                        lastArtSeekTreePollMs = 0L
                        lastNotifLyric = ""
                        bleClient.sendMusic(OrangeProtocol.MusicMessage.ClearLyrics)

                        if (isNewTrack) {
                            artSeekLiveLineSeq = 0
                            notifLyricSeq = 0
                            _currentLyricText.value = ""
                            scheduleTrackLyricsAcquisition(
                                trackKey = trackKey,
                                pkg = pkg,
                                title = title,
                                artist = artist,
                                durationMs = durationMs,
                            )
                        } else if (fetchedTrackLyrics?.trackKey != trackKey) {
                            scheduleTrackLyricsAcquisition(
                                trackKey = trackKey,
                                pkg = pkg,
                                title = title,
                                artist = artist,
                                durationMs = durationMs,
                            )
                        }
                    }

                    // 1. Push MusicMeta IMMEDIATELY (never wait for ArtSeek or online HTTP!)
                    val volPct = currentVolumePct()
                    val orangeMeta = OrangeProtocol.MusicMeta(
                        playing = playing,
                        volumePct = volPct,
                        durationMs = durationMs,
                        positionMs = positionMs,
                        title = OrangeProtocol.truncateUtf8(title, OrangeProtocol.MAX_MUSIC_TITLE_BYTES),
                        artist = OrangeProtocol.truncateUtf8(artist.ifBlank { "正在播放" }, OrangeProtocol.MAX_MUSIC_ARTIST_BYTES),
                    )
                    _currentMeta.value = orangeMeta

                    val shouldPushMeta = playing ||
                        lastSentPlaying != playing ||
                        lastSentVolume != volPct ||
                        (now - lastMetaSentMs) >= PAUSED_META_HEARTBEAT_MS
                    if (shouldPushMeta) {
                        lastSentPlaying = playing
                        lastSentVolume = volPct
                        lastMetaSentMs = now
                        bleClient.sendMusic(OrangeProtocol.MusicMessage.Meta(orangeMeta))
                    }

                    // 2. Synced multi-line lyrics (ArtSeek Full-Song QRC priority -> Fast Online LRC)
                    var handledLyrics = false
                    val readyTrack = fetchedTrackLyrics
                    val syncedLines = if (readyTrack != null && readyTrack.trackKey == trackKey) {
                        readyTrack.lines
                    } else {
                        emptyList()
                    }
                    if (syncedLines.isNotEmpty() && readyTrack != null) {
                        handledLyrics = true
                        _lyricsSource.value = readyTrack.source
                        val activeIdx = activeLyricIndexAt(syncedLines, positionMs)
                        _currentLyricText.value = syncedLines[activeIdx].text

                        val sourceUpgraded = syncedPushedTrackKey == trackKey &&
                            syncedPushedSource != readyTrack.source

                        if (syncedLines.size <= GLASSES_LYRIC_BUFFER_CAP) {
                            if (syncedPushedTrackKey != trackKey || sourceUpgraded) {
                                bleClient.sendMusic(OrangeProtocol.MusicMessage.ClearLyrics)
                                delay(12)
                                for (line in syncedLines) {
                                    if (!_liveActive.value) break
                                    bleClient.sendMusic(OrangeProtocol.MusicMessage.LyricLine(line))
                                    delay(12)
                                }
                                syncedPushedTrackKey = trackKey
                                syncedPushedSource = readyTrack.source
                                syncedWindowStart = 0
                                syncedWindowEnd = syncedLines.lastIndex
                            }
                        } else {
                            val desiredStart = (activeIdx - 3).coerceAtLeast(0)
                            val desiredEnd = (desiredStart + LRC_SLIDING_WINDOW_SIZE - 1)
                                .coerceAtMost(syncedLines.lastIndex)
                            val needReset = syncedPushedTrackKey != trackKey ||
                                sourceUpgraded ||
                                activeIdx < syncedWindowStart ||
                                activeIdx > syncedWindowEnd
                            if (needReset) {
                                bleClient.sendMusic(OrangeProtocol.MusicMessage.ClearLyrics)
                                delay(12)
                                for (i in desiredStart..desiredEnd) {
                                    if (!_liveActive.value) break
                                    bleClient.sendMusic(OrangeProtocol.MusicMessage.LyricLine(syncedLines[i]))
                                    delay(12)
                                }
                                syncedPushedTrackKey = trackKey
                                syncedPushedSource = readyTrack.source
                                syncedWindowStart = desiredStart
                                syncedWindowEnd = desiredEnd
                            } else if (desiredEnd > syncedWindowEnd) {
                                for (i in (syncedWindowEnd + 1)..desiredEnd) {
                                    if (!_liveActive.value) break
                                    bleClient.sendMusic(OrangeProtocol.MusicMessage.LyricLine(syncedLines[i]))
                                    delay(12)
                                }
                                syncedWindowEnd = desiredEnd
                                syncedWindowStart = maxOf(syncedWindowStart, syncedWindowEnd - (GLASSES_LYRIC_BUFFER_CAP - 1))
                            }
                        }
                    }

                    // 3. Live ArtSeek view-tree / lyric-controller single-line extraction
                    //    (for NetEase Cloud Music or QQ Music if full-track QRC isn't available yet)
                    if (!handledLyrics &&
                        (pkg == RootPowerController.PKG_QQ_MUSIC || pkg == RootPowerController.PKG_NETEASE_MUSIC) &&
                        settingsStore.state.value.artSeekMusicHookEnabled &&
                        artSeekClient.ensureConnected()
                    ) {
                        val shouldProbeTree = lastArtSeekLine.isBlank() ||
                            (playing && (now - lastArtSeekTreePollMs) >= ARTSEEK_LIVE_TREE_POLL_MS)
                        val lyricText = if (shouldProbeTree) {
                            lastArtSeekTreePollMs = now
                            probeLiveLyricLineViaArtSeek(pkg) ?: lastArtSeekLine
                        } else {
                            lastArtSeekLine
                        }
                        if (lyricText.isNotBlank()) {
                            handledLyrics = true
                            _lyricsSource.value = SOURCE_ARTSEEK
                            if (lyricText != lastArtSeekLine) {
                                if (syncedPushedTrackKey.isNotEmpty()) {
                                    bleClient.sendMusic(OrangeProtocol.MusicMessage.ClearLyrics)
                                    syncedPushedTrackKey = ""
                                    syncedPushedSource = ""
                                    syncedWindowStart = -1
                                    syncedWindowEnd = -1
                                }
                                lastArtSeekLine = lyricText
                                _currentLyricText.value = lyricText
                                val line = buildExpressiveSyllableLine(
                                    lineIndex = artSeekLiveLineSeq++,
                                    startMs = positionMs,
                                    durMs = 3_600,
                                    text = lyricText,
                                )
                                bleClient.sendMusic(OrangeProtocol.MusicMessage.LyricLine(line))
                            }
                        }
                    }

                    // 4. Instant fallback: status-bar / desktop-lyric notification or MediaSession subtitle
                    if (!handledLyrics) {
                        val pkgNotifs = if (pkg.isNotBlank()) {
                            NotificationBridge.allForPackage(pkg).ifEmpty {
                                listOfNotNull(NotificationBridge.latestForPackage(pkg))
                            }
                        } else {
                            emptyList()
                        }
                        val notifLyric = extractNotificationLyric(pkgNotifs, title, artist)
                            ?: extractMediaSubtitleLyric(mediaSubtitle, title, artist, album)
                        if (!notifLyric.isNullOrBlank()) {
                            _lyricsSource.value = SOURCE_NOTIFICATION
                            if (notifLyric != lastNotifLyric) {
                                lastNotifLyric = notifLyric
                                _currentLyricText.value = notifLyric
                                val line = buildExpressiveSyllableLine(
                                    lineIndex = notifLyricSeq++,
                                    startMs = positionMs,
                                    durMs = 3_600,
                                    text = notifLyric,
                                )
                                bleClient.sendMusic(OrangeProtocol.MusicMessage.LyricLine(line))
                            }
                        } else {
                            _lyricsSource.value = SOURCE_META_ONLY
                        }
                    }

                    delay(LIVE_TICK_MS)
                } else {
                    if (noTrackSinceMs == 0L) {
                        noTrackSinceMs = now
                    }
                    if (now - noTrackSinceMs >= NO_TRACK_GRACE_MS) {
                        if (hadLiveTrack) {
                            hadLiveTrack = false
                            bleClient.sendMusic(OrangeProtocol.MusicMessage.ClearLyrics)
                            bleClient.sendMusic(
                                OrangeProtocol.MusicMessage.Meta(
                                    OrangeProtocol.MusicMeta(
                                        playing = false,
                                        volumePct = currentVolumePct(),
                                        durationMs = 0L,
                                        positionMs = 0L,
                                        title = "",
                                        artist = "",
                                    ),
                                ),
                            )
                        }
                        currentTrackKey = ""
                        lastSentPlaying = null
                        lastArtSeekLine = ""
                        lastNotifLyric = ""
                        syncedPushedTrackKey = ""
                        syncedPushedSource = ""
                        syncedWindowStart = -1
                        syncedWindowEnd = -1
                        fetchedTrackLyrics = null
                        if (!_demoActive.value) {
                            _currentMeta.value = null
                            _currentLyricText.value = ""
                            _lyricsSource.value = SOURCE_IDLE
                        }
                    }
                    delay(IDLE_POLL_MS)
                }
            }
        }
    }

    /**
     * Launches non-blocking parallel acquisition for a new track:
     * 1. Instant RAM cache hit (`0ms`).
     * 2. ArtSeek Root full-track QRC syllable dump for QQ Music (~200–400ms, cancels HTTP on hit!).
     * 3. Fast domestic LRC lookup (NetEase -> QQ Music -> lrclib.net, 2.5s timeout each) as
     *    non-blocking fallback when ArtSeek isn't ready or another music player is active.
     */
    private fun scheduleTrackLyricsAcquisition(
        trackKey: String,
        pkg: String,
        title: String,
        artist: String,
        durationMs: Long,
    ) {
        val cached = synchronized(lrcCacheLock) { lrcCache[trackKey] }
        if (cached != null && cached.lines.isNotEmpty()) {
            fetchedTrackLyrics = cached
            onLog("[Music] 命中缓存歌词 (${cached.source}, ${cached.lines.size} 行): 《$title》")
            return
        }

        fetchedTrackLyrics = null
        artSeekTrackJob?.cancel()
        lrcFetchJob?.cancel()

        val tryArtSeekQq = pkg == RootPowerController.PKG_QQ_MUSIC &&
            settingsStore.state.value.artSeekMusicHookEnabled

        if (tryArtSeekQq) {
            artSeekTrackJob = scope.launch(Dispatchers.IO) {
                if (!artSeekClient.ensureConnected()) return@launch
                // Retry briefly (up to 4 attempts, 450ms apart) in case QQ Music just switched track
                // and is still parsing the QRC file into com.lyricengine.base.k.
                for (attempt in 0 until 4) {
                    if (!isActive || !_liveActive.value) return@launch
                    val lines = probeQqMusicFullTrackViaArtSeek(title, artist, durationMs)
                    if (lines.isNotEmpty()) {
                        val entry = CachedTrackLyrics(
                            trackKey = trackKey,
                            source = SOURCE_ARTSEEK,
                            lines = lines,
                        )
                        synchronized(lrcCacheLock) { lrcCache[trackKey] = entry }
                        fetchedTrackLyrics = entry
                        lrcFetchJob?.cancel()
                        onLog("[Music] ArtSeek 逐字 QRC 歌词就绪 (${lines.size} 行): 《$title》 - $artist")
                        return@launch
                    }
                    if (attempt < 3) delay(450L)
                }
            }
        }

        lrcFetchJob = scope.launch(Dispatchers.IO) {
            // Give ArtSeek QRC a brief 220ms head start on QQ Music so we avoid redundant HTTP calls
            if (tryArtSeekQq) {
                delay(220L)
                if (fetchedTrackLyrics?.trackKey == trackKey && fetchedTrackLyrics?.lines?.isNotEmpty() == true) {
                    return@launch
                }
            }
            val result = fetchOnlineLrc(title, artist, durationMs)
            // Never overwrite superior ArtSeek QRC syllable lyrics that arrived while HTTP was in flight
            val existing = fetchedTrackLyrics
            if (existing != null && existing.trackKey == trackKey &&
                existing.source == SOURCE_ARTSEEK && existing.lines.isNotEmpty()
            ) {
                return@launch
            }
            when (result) {
                is LrcFetchResult.Found -> {
                    val entry = CachedTrackLyrics(
                        trackKey = trackKey,
                        source = SOURCE_ONLINE_LRC,
                        lines = result.lines,
                    )
                    synchronized(lrcCacheLock) { lrcCache[trackKey] = entry }
                    fetchedTrackLyrics = entry
                    onLog("[Music] 在线 LRC 同步就绪 (${result.provider}, ${result.lines.size} 行): 《$title》 - $artist")
                }
                LrcFetchResult.NotFound -> {
                    onLog("[Music] 未找到在线同步 LRC: 《$title》 - $artist")
                }
                is LrcFetchResult.NetworkError -> {
                    onLog("[WARN] 在线 LRC 获取失败: ${result.reason}")
                }
            }
        }
    }

    private sealed class LrcFetchResult {
        data class Found(val lines: List<OrangeProtocol.MusicLyricLine>, val provider: String) : LrcFetchResult()
        data object NotFound : LrcFetchResult()
        data class NetworkError(val reason: String) : LrcFetchResult()
    }

    /**
     * Fast domestic-first online synced LRC lookup (2.5s timeout per call):
     * 1. NetEase Cloud Music public API (`music.163.com`) — fast & reliable in China
     * 2. QQ Music public API (`c.y.qq.com`) — fast & reliable in China
     * 3. `lrclib.net` (`/api/get` -> `/api/search`) — international fallback only
     */
    private fun fetchOnlineLrc(
        title: String,
        artist: String,
        durationMs: Long,
    ): LrcFetchResult {
        val cleanTitle = title.trim()
        val cleanArtist = artist.trim()
        if (cleanTitle.isBlank()) return LrcFetchResult.NotFound

        var lastError: String? = null

        // 1. NetEase Cloud Music public LRC API
        when (val ne = fetchNeteaseOnlineLrc(cleanTitle, cleanArtist, durationMs)) {
            is LrcFetchResult.Found -> return ne
            is LrcFetchResult.NetworkError -> lastError = ne.reason
            LrcFetchResult.NotFound -> Unit
        }

        // 2. QQ Music public LRC API
        when (val qq = fetchQqMusicOnlineLrc(cleanTitle, cleanArtist, durationMs)) {
            is LrcFetchResult.Found -> return qq
            is LrcFetchResult.NetworkError -> lastError = qq.reason
            LrcFetchResult.NotFound -> Unit
        }

        // 3. Fallback: lrclib.net (only if both domestic APIs missed)
        val getUrl = buildString {
            append("https://lrclib.net/api/get?track_name=")
            append(URLEncoder.encode(cleanTitle, "UTF-8"))
            if (cleanArtist.isNotBlank()) {
                append("&artist_name=")
                append(URLEncoder.encode(cleanArtist, "UTF-8"))
            }
        }
        when (val resp = httpGetJson(getUrl)) {
            is HttpJsonResponse.Ok -> {
                val obj = runCatching { JSONObject(resp.body) }.getOrNull()
                val synced = obj?.optString("syncedLyrics", "").orEmpty()
                if (synced.isNotBlank() && synced != "null") {
                    val parsed = parseLrcLyrics(synced, durationMs)
                    if (parsed.isNotEmpty()) return LrcFetchResult.Found(parsed, "lrclib")
                }
            }
            is HttpJsonResponse.Error -> lastError = resp.reason
            HttpJsonResponse.NotFound -> Unit
        }

        val strippedTitle = cleanTitle.replace(TITLE_SUFFIX_REGEX, "").trim().ifBlank { cleanTitle }
        val primaryArtist = cleanArtist.split('/', '、', ',', '&').firstOrNull()?.trim().orEmpty()
        val searchUrl = buildString {
            append("https://lrclib.net/api/search?track_name=")
            append(URLEncoder.encode(strippedTitle, "UTF-8"))
            if (primaryArtist.isNotBlank()) {
                append("&artist_name=")
                append(URLEncoder.encode(primaryArtist, "UTF-8"))
            }
        }
        return when (val resp = httpGetJson(searchUrl)) {
            is HttpJsonResponse.Ok -> {
                val arr = runCatching { JSONArray(resp.body) }.getOrNull()
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        val item = arr.optJSONObject(i) ?: continue
                        val synced = item.optString("syncedLyrics", "")
                        if (synced.isNotBlank() && synced != "null") {
                            val parsed = parseLrcLyrics(synced, durationMs)
                            if (parsed.isNotEmpty()) return LrcFetchResult.Found(parsed, "lrclib-search")
                        }
                    }
                }
                LrcFetchResult.NotFound
            }
            HttpJsonResponse.NotFound -> if (lastError != null) LrcFetchResult.NetworkError(lastError) else LrcFetchResult.NotFound
            is HttpJsonResponse.Error -> LrcFetchResult.NetworkError(resp.reason)
        }
    }

    private fun fetchNeteaseOnlineLrc(
        title: String,
        artist: String,
        durationMs: Long,
    ): LrcFetchResult {
        val query = if (artist.isNotBlank()) "$title $artist" else title
        val searchUrl = "https://music.163.com/api/search/get/web?csrf_token=&type=1&limit=5&s=" +
            URLEncoder.encode(query, "UTF-8")
        val headers = mapOf("Referer" to "https://music.163.com/")
        val songId = when (val resp = httpGetJson(searchUrl, headers)) {
            is HttpJsonResponse.Ok -> parseNeteaseSearchSongId(resp.body, title, artist)
            HttpJsonResponse.NotFound -> return LrcFetchResult.NotFound
            is HttpJsonResponse.Error -> return LrcFetchResult.NetworkError("NetEase: ${resp.reason}")
        } ?: return LrcFetchResult.NotFound

        val lrcUrl = "https://music.163.com/api/song/lyric?id=$songId&lv=1&kv=1&tv=-1"
        return when (val resp = httpGetJson(lrcUrl, headers)) {
            is HttpJsonResponse.Ok -> {
                val raw = parseNeteaseLyricJson(resp.body)
                if (!raw.isNullOrBlank()) {
                    val parsed = parseLrcLyrics(raw, durationMs)
                    if (parsed.isNotEmpty()) return LrcFetchResult.Found(parsed, "网易云 LRC")
                }
                LrcFetchResult.NotFound
            }
            HttpJsonResponse.NotFound -> LrcFetchResult.NotFound
            is HttpJsonResponse.Error -> LrcFetchResult.NetworkError("NetEase LRC: ${resp.reason}")
        }
    }

    private fun fetchQqMusicOnlineLrc(
        title: String,
        artist: String,
        durationMs: Long,
    ): LrcFetchResult {
        val query = if (artist.isNotBlank()) "$title $artist" else title
        val searchUrl = "https://c.y.qq.com/soso/fcgi-bin/client_search_cp?p=1&n=5&format=json&w=" +
            URLEncoder.encode(query, "UTF-8")
        val headers = mapOf("Referer" to "https://y.qq.com/")
        val songMid = when (val resp = httpGetJson(searchUrl, headers)) {
            is HttpJsonResponse.Ok -> parseQqSearchSongMid(resp.body, title, artist)
            HttpJsonResponse.NotFound -> return LrcFetchResult.NotFound
            is HttpJsonResponse.Error -> return LrcFetchResult.NetworkError("QQ API: ${resp.reason}")
        } ?: return LrcFetchResult.NotFound

        val lrcUrl = "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid=" +
            URLEncoder.encode(songMid, "UTF-8") + "&format=json&nobase64=1"
        return when (val resp = httpGetJson(lrcUrl, headers)) {
            is HttpJsonResponse.Ok -> {
                val raw = parseQqOnlineLyricJson(resp.body)
                if (!raw.isNullOrBlank()) {
                    val parsed = parseLrcLyrics(raw, durationMs)
                    if (parsed.isNotEmpty()) return LrcFetchResult.Found(parsed, "QQ 音乐 LRC")
                }
                LrcFetchResult.NotFound
            }
            HttpJsonResponse.NotFound -> LrcFetchResult.NotFound
            is HttpJsonResponse.Error -> LrcFetchResult.NetworkError("QQ LRC: ${resp.reason}")
        }
    }

    private sealed class HttpJsonResponse {
        data class Ok(val body: String) : HttpJsonResponse()
        data object NotFound : HttpJsonResponse()
        data class Error(val reason: String) : HttpJsonResponse()
    }

    private fun httpGetJson(
        urlString: String,
        extraHeaders: Map<String, String> = emptyMap(),
    ): HttpJsonResponse {
        var conn: HttpURLConnection? = null
        return try {
            conn = (URL(urlString).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = LRC_HTTP_TIMEOUT_MS
                readTimeout = LRC_HTTP_TIMEOUT_MS
                setRequestProperty("Accept", "application/json, text/plain, */*")
                setRequestProperty("User-Agent", "Mozilla/5.0 (Linux; Android 15) RayNeoOrangeOS/1.0")
                for ((k, v) in extraHeaders) {
                    setRequestProperty(k, v)
                }
            }
            val code = conn.responseCode
            when {
                code in 200..299 -> {
                    val text = conn.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
                    HttpJsonResponse.Ok(text)
                }
                code == 404 -> HttpJsonResponse.NotFound
                else -> HttpJsonResponse.Error("HTTP $code")
            }
        } catch (e: Exception) {
            HttpJsonResponse.Error(e.message ?: e.javaClass.simpleName)
        } finally {
            conn?.disconnect()
        }
    }

    fun stopLiveCollection() {
        liveJob?.cancel()
        liveJob = null
        artSeekTrackJob?.cancel()
        artSeekTrackJob = null
        lrcFetchJob?.cancel()
        lrcFetchJob = null
        _liveActive.value = false
        if (!_demoActive.value) {
            _lyricsSource.value = SOURCE_IDLE
        }
    }

    /**
     * One-tap realistic karaoke syllable lyric demo (`晴天`, `富士山下`, `兰亭序`).
     * Pushes ALL lines of the active track upfront (and on every track switch) so the glasses'
     * vertical spring lyric stage renders prev + active gradient-sweeping + next 2 upcoming lines,
     * while updating `Meta.positionMs` smoothly every `250 ms`.
     */
    fun startDemoStream(trackIndex: Int = 0) {
        stopLiveCollection()
        demoJob?.cancel()
        demoTrackIndex = ((trackIndex % DEMO_TRACKS.size) + DEMO_TRACKS.size) % DEMO_TRACKS.size
        demoLineIndex = 0
        demoPaused = false
        _demoActive.value = true
        _lyricsSource.value = SOURCE_DEMO
        onLog("[Music] 启动多行逐字歌词演示流: 《${DEMO_TRACKS[demoTrackIndex].title}》")

        demoJob = scope.launch(Dispatchers.IO) {
            bleClient.sendHandoff(OrangeProtocol.HandoffCmd.START_MUSIC)
            delay(80)

            var activeTrackIdx = -1
            var posMs = 0L
            var lastSentPaused = false
            var pausedHeartbeatTicks = 0

            while (isActive && _demoActive.value) {
                val trackIdxNow = demoTrackIndex
                val track = DEMO_TRACKS[trackIdxNow]

                if (activeTrackIdx != trackIdxNow) {
                    activeTrackIdx = trackIdxNow
                    demoLineIndex = 0
                    posMs = track.initialPosMs
                    lastSentPaused = demoPaused
                    pausedHeartbeatTicks = 0
                    pushFullTrackToGlasses(track, posMs, playing = !demoPaused)
                }

                val curIdx = track.activeLineIndexAt(posMs)
                demoLineIndex = curIdx
                _currentLyricText.value = track.lines[curIdx].text

                val isPausedNow = demoPaused
                val shouldSendMeta = !isPausedNow || (isPausedNow != lastSentPaused) || (pausedHeartbeatTicks % 4 == 0)
                if (shouldSendMeta) {
                    lastSentPaused = isPausedNow
                    val meta = OrangeProtocol.MusicMeta(
                        playing = !isPausedNow,
                        volumePct = currentVolumePct(),
                        durationMs = track.durationMs,
                        positionMs = posMs,
                        title = track.title,
                        artist = track.artist,
                    )
                    _currentMeta.value = meta
                    bleClient.sendMusic(OrangeProtocol.MusicMessage.Meta(meta))
                }

                delay(DEMO_META_TICK_MS)

                if (activeTrackIdx == demoTrackIndex) {
                    if (!demoPaused) {
                        pausedHeartbeatTicks = 0
                        posMs += DEMO_META_TICK_MS
                        if (posMs >= track.loopEndMs) {
                            posMs = track.initialPosMs
                        }
                    } else {
                        pausedHeartbeatTicks++
                    }
                }
            }
        }
    }

    private suspend fun pushFullTrackToGlasses(
        track: DemoTrack,
        initialPosMs: Long,
        playing: Boolean,
    ) {
        onLog("[Music] 同步整首演示歌词 (${track.lines.size} 行): 《${track.title}》 - ${track.artist}")
        bleClient.sendMusic(OrangeProtocol.MusicMessage.ClearLyrics)
        delay(20)

        val initMeta = OrangeProtocol.MusicMeta(
            playing = playing,
            volumePct = currentVolumePct(),
            durationMs = track.durationMs,
            positionMs = initialPosMs,
            title = track.title,
            artist = track.artist,
        )
        _currentMeta.value = initMeta
        _currentLyricText.value = track.lines.firstOrNull()?.text.orEmpty()
        bleClient.sendMusic(OrangeProtocol.MusicMessage.Meta(initMeta))

        // Push ALL lines (0..lines.size-1) upfront so glasses render prev + active + next 2 lines
        for (i in track.lines.indices) {
            if (!_demoActive.value) break
            val lyricLine = track.toProtocolLyricLine(i)
            bleClient.sendMusic(OrangeProtocol.MusicMessage.LyricLine(lyricLine))
            delay(25)
        }
    }

    fun stopDemoStream(sendClear: Boolean = true) {
        val wasRunning = _demoActive.value
        demoJob?.cancel()
        demoJob = null
        _demoActive.value = false
        if (wasRunning && !_liveActive.value) {
            _currentMeta.value = null
            _currentLyricText.value = ""
            _lyricsSource.value = SOURCE_IDLE
        }
        if (wasRunning && sendClear) {
            onLog("[Music] 停止音乐演示流")
            scope.launch(Dispatchers.IO) {
                bleClient.sendMusic(OrangeProtocol.MusicMessage.ClearLyrics)
            }
        }
    }

    fun resumeDemoStream() {
        startDemoStream(trackIndex = demoTrackIndex)
    }

    fun pausePolling() {
        liveJob?.cancel()
        liveJob = null
        artSeekTrackJob?.cancel()
        artSeekTrackJob = null
        lrcFetchJob?.cancel()
        lrcFetchJob = null
        demoJob?.cancel()
        demoJob = null
        _liveActive.value = false
        _demoActive.value = false
    }

    fun togglePlayPause() {
        dispatchLocalControl(OrangeProtocol.MusicControl.TogglePlay)
    }

    fun skipNext() {
        dispatchLocalControl(OrangeProtocol.MusicControl.Next)
    }

    fun skipPrevious() {
        dispatchLocalControl(OrangeProtocol.MusicControl.Prev)
    }

    fun dispatchLocalControl(ctrl: OrangeProtocol.MusicControl) {
        scope.launch(Dispatchers.IO) {
            handleIncomingMusicControl(ctrl)
        }
    }

    fun stopAll(sendClear: Boolean = true) {
        stopDemoStream(sendClear = sendClear)
        stopLiveCollection()
    }

    private suspend fun handleIncomingMusicControl(ctrl: OrangeProtocol.MusicControl) {
        onLog("[Music] 收到眼镜音乐控制: $ctrl")
        if (_demoActive.value) {
            when (ctrl) {
                OrangeProtocol.MusicControl.TogglePlay -> {
                    demoPaused = !demoPaused
                    _currentMeta.value = _currentMeta.value?.copy(playing = !demoPaused)
                }
                OrangeProtocol.MusicControl.Next -> {
                    demoTrackIndex = (demoTrackIndex + 1) % DEMO_TRACKS.size
                    demoLineIndex = 0
                }
                OrangeProtocol.MusicControl.Prev -> {
                    demoTrackIndex = (demoTrackIndex - 1 + DEMO_TRACKS.size) % DEMO_TRACKS.size
                    demoLineIndex = 0
                }
                is OrangeProtocol.MusicControl.VolumeDelta -> adjustVolume(ctrl.delta)
            }
            return
        }

        val controller = NotificationBridge.getActiveMediaController(context)
        when (ctrl) {
            OrangeProtocol.MusicControl.TogglePlay -> {
                if (controller != null) {
                    if (controller.playbackState?.state == PlaybackState.STATE_PLAYING) {
                        controller.transportControls.pause()
                    } else {
                        controller.transportControls.play()
                    }
                } else {
                    dispatchMediaKey(KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE)
                }
            }
            OrangeProtocol.MusicControl.Next -> {
                if (controller != null) controller.transportControls.skipToNext()
                else dispatchMediaKey(KeyEvent.KEYCODE_MEDIA_NEXT)
            }
            OrangeProtocol.MusicControl.Prev -> {
                if (controller != null) controller.transportControls.skipToPrevious()
                else dispatchMediaKey(KeyEvent.KEYCODE_MEDIA_PREVIOUS)
            }
            is OrangeProtocol.MusicControl.VolumeDelta -> {
                adjustVolume(ctrl.delta)
            }
        }
    }

    private suspend fun adjustVolume(deltaPct: Int) {
        val max = audioManager.getStreamMaxVolume(AudioManager.STREAM_MUSIC).coerceAtLeast(1)
        val cur = audioManager.getStreamVolume(AudioManager.STREAM_MUSIC)
        val step = if (deltaPct >= 0) 1 else -1
        val target = (cur + step).coerceIn(0, max)
        runCatching {
            audioManager.setStreamVolume(AudioManager.STREAM_MUSIC, target, 0)
        }
        val existing = _currentMeta.value
        if (existing != null) {
            val updated = existing.copy(volumePct = currentVolumePct())
            _currentMeta.value = updated
            bleClient.sendMusic(OrangeProtocol.MusicMessage.Meta(updated))
        }
    }

    private fun dispatchMediaKey(keyCode: Int) {
        val now = SystemClock.uptimeMillis()
        audioManager.dispatchMediaKeyEvent(KeyEvent(now, now, KeyEvent.ACTION_DOWN, keyCode, 0))
        audioManager.dispatchMediaKeyEvent(KeyEvent(now, now, KeyEvent.ACTION_UP, keyCode, 0))
    }

    private fun computeLivePositionMs(pb: PlaybackState?): Long {
        if (pb == null) return 0L
        var pos = pb.position
        if (pb.state == PlaybackState.STATE_PLAYING && pb.lastPositionUpdateTime > 0) {
            val delta = SystemClock.elapsedRealtime() - pb.lastPositionUpdateTime
            pos += (delta * pb.playbackSpeed).toLong()
        }
        return pos.coerceAtLeast(0L)
    }

    /**
     * Live-verified single-shot ArtSeek extraction of QQ Music's complete QRC syllable lyric
     * document (`com.lyricengine.base.k` -> `e.array[]` of `com.lyricengine.base.u` -> `g[]` of
     * `com.lyricengine.base.a`).
     *
     * Priority:
     * 1. `com.tencent.qqmusic:QQPlayerService` (holds the active track's original QRC `a=20, j=true`
     *    and translation LRC `a=10, j=false`; stays alive even when phone screen is OFF!).
     * 2. `com.tencent.qqmusic` main process (`com.lyricengine.base.k` matched by track title `b`,
     *    preferring `j=true, a=20, g=0`, followed by `dumpobj` at depth 5).
     *
     * Intentionally does NOT fall back to `com.lyricengine.ui.base.f`: those objects have no track
     * title (risking stale lyrics right after a track switch) and mix original, translation, and
     * UI-wrapped line fragments.
     */
    private suspend fun probeQqMusicFullTrackViaArtSeek(
        title: String,
        artist: String,
        durationMs: Long,
    ): List<OrangeProtocol.MusicLyricLine> {
        // 1. QQPlayerService background service (active track, works screen-off!)
        val svcSpec = ArtSeekWire.buildScanDumpQuerySpec(
            typePattern = QQ_LYRIC_DOC_CLASS,
            limit = 4,
            dumpDepth = 6,
            collection = true,
        )
        val svcRes = artSeekClient.query(PKG_QQ_MUSIC_PLAYER_SERVICE, svcSpec).getOrNull()
        if (svcRes != null) {
            val parsed = parseQqMusicFullQrcDoc(svcRes, expectedTitle = title, trackDurationMs = durationMs)
            if (parsed.isNotEmpty()) return parsed
        }

        // 2. Main process com.lyricengine.base.k (light depth=1 scan to pick best matching doc addr, then dump depth=5)
        val indexSpec = ArtSeekWire.buildScanDumpQuerySpec(
            typePattern = QQ_LYRIC_DOC_CLASS,
            limit = 24,
            dumpDepth = 1,
            collection = true,
        )
        val indexRes = artSeekClient.query(RootPowerController.PKG_QQ_MUSIC, indexSpec).getOrNull()
        val matchAddr = indexRes?.let { findMatchingQqLyricDocAddr(it, expectedTitle = title) }
        if (!matchAddr.isNullOrBlank()) {
            val docDump = artSeekClient.dumpobj(RootPowerController.PKG_QQ_MUSIC, matchAddr, depth = 5).getOrNull()
            if (docDump != null) {
                val parsed = parseQqMusicFullQrcDoc(docDump, expectedTitle = title, trackDurationMs = durationMs)
                if (parsed.isNotEmpty()) return parsed
            }
        }

        return emptyList()
    }

    private suspend fun probeLiveLyricLineViaArtSeek(pkg: String): String? {
        // 1. Primary: inspect visible view tree (text + desc) with screen-off DecorView support
        val treeRes = artSeekClient.tree(pkg, maxDepth = MUSIC_TREE_MAX_DEPTH).getOrNull()
        val fromTree = treeRes?.let { parseQqMusicLyricFromTree(it) }
        if (!fromTree.isNullOrBlank()) return fromTree

        // 2. Secondary: scan targeted lyric controllers/views (avoid bare `*Lyric*` which fills limit with enums!)
        val targetPatterns = if (pkg == RootPowerController.PKG_QQ_MUSIC) {
            listOf("*StatusBarLyric*", "*RemoteLyric*", "*DesktopLyric*", "*LyricController*")
        } else {
            listOf("*LyricView*", "*LyricController*", "*DesktopLyric*", "*MiniLyric*")
        }
        for (pattern in targetPatterns) {
            val spec = ArtSeekWire.buildScanDumpQuerySpec(
                typePattern = pattern,
                limit = 8,
                dumpDepth = 2,
                collection = true,
            )
            val queryRes = artSeekClient.query(pkg, spec).getOrNull() ?: continue
            val hit = parseQqMusicLyricFromQuery(queryRes)
            if (!hit.isNullOrBlank()) return hit
        }
        return null
    }

    /**
     * Backward-compatible wrapper delegating to [buildExpressiveSyllableLine].
     */
    fun buildUniformSyllableLine(
        lineIndex: Int,
        startMs: Long,
        durMs: Int,
        text: String,
    ): OrangeProtocol.MusicLyricLine = buildExpressiveSyllableLine(lineIndex, startMs, durMs, text)

    internal data class DemoLine(
        val startMs: Long,
        val durMs: Int,
        val text: String,
    )

    internal data class DemoTrack(
        val title: String,
        val artist: String,
        val durationMs: Long,
        val initialPosMs: Long,
        val loopEndMs: Long,
        val lines: List<DemoLine>,
    ) {
        fun activeLineIndexAt(posMs: Long): Int {
            var slot = 0
            for (i in lines.indices) {
                if (lines[i].startMs <= posMs) {
                    slot = i
                }
            }
            return slot
        }

        fun toProtocolLyricLine(index: Int): OrangeProtocol.MusicLyricLine {
            val line = lines[index]
            return buildExpressiveSyllableLine(
                lineIndex = index,
                startMs = line.startMs,
                durMs = line.durMs,
                text = line.text,
            )
        }
    }

    companion object {
        const val DEMO_META_TICK_MS: Long = 250L
        const val LIVE_TICK_MS: Long = 250L
        const val IDLE_POLL_MS: Long = 800L
        const val PAUSED_META_HEARTBEAT_MS: Long = 2_000L
        const val NO_TRACK_GRACE_MS: Long = 2_000L
        const val LRC_HTTP_TIMEOUT_MS: Int = 2_500
        const val LRC_CACHE_MAX_ENTRIES: Int = 32
        const val MUSIC_TREE_MAX_DEPTH: Int = 18
        private const val ARTSEEK_LIVE_TREE_POLL_MS: Long = 350L
        private const val GLASSES_LYRIC_BUFFER_CAP: Int = 16
        private const val LRC_SLIDING_WINDOW_SIZE: Int = 14

        const val PKG_QQ_MUSIC_PLAYER_SERVICE = "com.tencent.qqmusic:QQPlayerService"
        const val QQ_LYRIC_DOC_CLASS = "com.lyricengine.base.k"
        const val QQ_LYRIC_UI_LINE_CLASS = "com.lyricengine.ui.base.f"

        val SUPPORTED_MUSIC_PACKAGES = setOf(
            RootPowerController.PKG_QQ_MUSIC,
            RootPowerController.PKG_NETEASE_MUSIC,
            "com.kugou.android",
            "com.kuwo.player",
            "cn.kuwo.player",
            RootPowerController.PKG_APPLE_MUSIC,
            RootPowerController.PKG_SPOTIFY,
            "com.luna.music",
        )

        const val SOURCE_IDLE = "未播放"
        const val SOURCE_NOTIFICATION = "通知栏歌词"
        const val SOURCE_ONLINE_LRC = "在线 LRC 歌词"
        const val SOURCE_ARTSEEK = "ArtSeek 逐字"
        const val SOURCE_META_ONLY = "仅曲目信息"
        const val SOURCE_DEMO = "模拟演示"

        private val LRC_TIMESTAMP_REGEX = Regex("""\[(\d{1,3}):(\d{2})(?:[.:](\d{1,3}))?]""")
        private val LRC_METADATA_TAG_REGEX = Regex("""^\[[a-zA-Z]{2,8}:.*]$""")
        private val TITLE_SUFFIX_REGEX = Regex("""\s*[(\[（【].*?[)\]）】]\s*$""")
        private val TIMESTAMP_REGEX = Regex("""^\d{1,2}:\d{2}(?::\d{2})?$""")
        private val PURE_NUMBER_REGEX = Regex("""^[\d.,%+\-/\s]+$""")
        private val NON_ALNUM_REGEX = Regex("""[\s\-_·.,!?'":;()\[\]（）【】/\\]+""")

        private val UI_CHROME_LABELS = setOf(
            "播放", "暂停", "上一首", "下一首", "收藏", "喜欢", "评论", "分享", "下载",
            "歌词", "歌曲", "推荐", "音效", "标准", "高清", "臻品", "更多", "弹幕",
            "倍速", "关闭", "返回", "搜索", "列表", "歌单", "MV", "SQ", "HQ", "VIP",
            "正在载入…", "正在载入", "正在加载", "正在加载…", "加载中", "加载中…",
            "综合 按钮", "歌曲 按钮", "歌词 按钮", "满意", "不满意", "首页", "我的",
        )
        private val LIGHT_PARTICLES = setOf('的', '了', '着', '地', '得', '那', '一', '而', '如', '在', '就')
        private val QUERY_LYRIC_KEYS = listOf(
            "currentLine",
            "mCurrentLine",
            "currentSentence",
            "lyric",
            "mLyric",
            "sentence",
            "mSentence",
            "mText",
            "text",
            "content",
        )

        private val PLAYER_ACTIVITY_POSITIVE_TOKENS = listOf(
            "newplayeractivity", "baseplayeractivity", "halffoldedplayeractivity",
            "horizontalscreenplayeractivity", "quicklistenplayeractivity",
            "playeractivity", "musicplayeractivity", "playingactivity",
            "nowplayingactivity", "lyricactivity", "lyricsactivity",
            "karaokeactivity", "audioplayeractivity", "fullplayeractivity",
            "playpageactivity", "audioplayactivity", "songplayactivity",
            "playeruiactivity",
        )

        private val PLAYER_ACTIVITY_NEGATIVE_TOKENS = listOf(
            "appstarteractivity", "mainactivity", "homeactivity", "launcheractivity",
            "splashactivity", "searchactivity", "settingactivity", "settingsactivity",
            "downloadlyric", "playlistactivity", "albumactivity", "loginactivity",
            "webviewactivity", "miniplayer", "mvplayer", "videoplayer",
        )

        private val MINIBAR_CONTAINER_TOKENS = listOf(
            "minibar", "mini_bar", "miniplayer", "mini_player",
            "maindesknavigate", "bottomnavigate", "bottombar", "tabbar",
        )

        private val FULLSCREEN_LYRIC_VIEW_TOKENS = listOf(
            "multianimationlyricview", "linefeedanimationlyricview",
            "interactivelyricplayer", "danmulyricview", "lyricblurringview",
            "playermultilinelyric", "fulllyricview", "karaokelyricview",
            "lrcview", "lyricscrollview", "playerlyricview",
        )

        private val HOME_CHROME_TEXTS = setOf(
            "搜索音乐、视频、歌单、歌手、用户", "搜索音乐", "发现好音乐", "每日推荐", "排行榜", "播客",
        )

        fun isSupportedMusicPackage(pkg: String?): Boolean =
            !pkg.isNullOrBlank() && pkg in SUPPORTED_MUSIC_PACKAGES

        /**
         * Returns `true` when [activityName] explicitly identifies a dedicated music player or
         * lyric screen (e.g. QQ Music `NewPlayerActivity`, NetEase `PlayerActivity`).
         * Home/browse/search shells like QQ Music `AppStarterActivity` and `MainActivity` return `false`.
         */
        internal fun isPlayerOrLyricActivityName(
            packageName: String?,
            activityName: String?,
        ): Boolean {
            if (!isSupportedMusicPackage(packageName) || activityName.isNullOrBlank()) return false
            val norm = activityName.trim().lowercase()
            if (PLAYER_ACTIVITY_NEGATIVE_TOKENS.any { norm.contains(it) }) return false
            if (PLAYER_ACTIVITY_POSITIVE_TOKENS.any { norm.contains(it) }) return true
            val simple = norm.substringAfterLast('.').substringAfterLast('$')
            return (simple.contains("player") || simple.contains("lyric") || simple.contains("nowplaying")) &&
                !simple.contains("video") && !simple.contains("mv") && !simple.contains("mini") &&
                !simple.contains("download") && !simple.contains("setting")
        }

        internal fun isExplicitNonPlayerActivityName(activityName: String?): Boolean {
            if (activityName.isNullOrBlank()) return false
            val norm = activityName.trim().lowercase()
            // Note: AppStarterActivity & MainActivity are single-activity shells on some apps,
            // so only truly non-player sub-activities short-circuit ArtSeek tree inspection.
            return norm.contains("searchactivity") ||
                norm.contains("settingactivity") ||
                norm.contains("settingsactivity") ||
                norm.contains("loginactivity") ||
                norm.contains("webviewactivity") ||
                norm.contains("splashactivity") ||
                norm.contains("downloadlyric") ||
                norm.contains("mvplayer") ||
                norm.contains("videoplayer")
        }

        /**
         * Inspects an `artseek` `tree` response for a foreground music app to decide whether the
         * user is genuinely viewing a player/lyric screen (and NOT just browsing home/search/playlists
         * with a tiny bottom MiniBar).
         */
        internal fun isPlayerOrLyricViewTree(treeJson: JSONObject): Boolean {
            if (treeJson.has("ok") && !treeJson.optBoolean("ok", false)) return false

            var hasFullscreenLyricView = false
            var hasSeekBar = false
            var hasTimestamp = false
            var hasPlayControl = false
            var hasPlayerContainer = false
            var hasHomeChrome = false
            var visibleLyricTextCount = 0

            fun nodeHeight(node: JSONObject): Int {
                val lb = node.optJSONObject("localBounds") ?: node.optJSONObject("bounds") ?: return -1
                return lb.optInt("bottom", 0) - lb.optInt("top", 0)
            }

            fun walk(node: Any?, ignoreEffectiveVisible: Boolean, isDecorRoot: Boolean, inMiniBar: Boolean) {
                if (node == null) return
                when (node) {
                    is JSONObject -> {
                        val isRootEnvelope = node.has("tree") && node.optJSONObject("tree") != null
                        val nextIgnore = if (isRootEnvelope) {
                            ignoreEffectiveVisible || AmapNavCollector.isWindowEffectivelyHidden(node)
                        } else if (!ignoreEffectiveVisible &&
                            node.optString("className", "").endsWith("DecorView") &&
                            node.has("effectiveVisible") &&
                            !node.optBoolean("effectiveVisible", true)
                        ) {
                            true
                        } else {
                            ignoreEffectiveVisible
                        }
                        val decorRoot = isDecorRoot ||
                            (nextIgnore && node.optString("className", "").endsWith("DecorView"))

                        if (!isRootEnvelope && !AmapNavCollector.isNodeVisible(node, nextIgnore, decorRoot)) {
                            return
                        }

                        val cls = node.optString("className", "")
                        val clsLower = cls.lowercase()
                        val nowInMiniBar = inMiniBar || MINIBAR_CONTAINER_TOKENS.any { clsLower.contains(it) }
                        if (clsLower.contains("maindesknavigate")) {
                            hasHomeChrome = true
                        }

                        if (!nowInMiniBar) {
                            val h = nodeHeight(node)
                            if (FULLSCREEN_LYRIC_VIEW_TOKENS.any { clsLower.contains(it) }) {
                                if (h < 0 || h >= 80) hasFullscreenLyricView = true
                            } else if ((clsLower.contains("lyricview") || clsLower.contains("lrcview")) &&
                                !clsLower.contains("singlelyricview")
                            ) {
                                if (h < 0 || h >= 100) hasFullscreenLyricView = true
                            } else if (clsLower.contains("singlelyricview") && h >= 120) {
                                hasFullscreenLyricView = true
                            }

                            if (clsLower.contains("seekbar") && !clsLower.contains("seekbarcover")) {
                                hasSeekBar = true
                            }
                            if (clsLower.contains("playerlyric") || clsLower.contains("playersong") ||
                                clsLower.contains("nowplaying") || clsLower.contains("fullplayer")
                            ) {
                                hasPlayerContainer = true
                            }

                            val txt = node.optString("text", "").trim()
                            val desc = node.optString("desc", "").trim()
                            for (s in listOf(txt, desc)) {
                                if (s.isEmpty()) continue
                                if (s in HOME_CHROME_TEXTS || s.startsWith("搜索音乐")) {
                                    hasHomeChrome = true
                                }
                                if (TIMESTAMP_REGEX.matches(s)) {
                                    hasTimestamp = true
                                }
                                if (s == "播放" || s == "暂停" || s == "上一首" || s == "下一首" ||
                                    s.contains("播放/暂停")
                                ) {
                                    hasPlayControl = true
                                }
                                if ((clsLower.contains("lyric") || clsLower.contains("lrc")) &&
                                    isValidLyricCandidate(s) && (h < 0 || h >= 80)
                                ) {
                                    visibleLyricTextCount++
                                }
                            }
                        }

                        for (k in listOf("data", "roots", "tree", "children")) {
                            if (node.has(k)) {
                                walk(
                                    node = node.opt(k),
                                    ignoreEffectiveVisible = nextIgnore,
                                    isDecorRoot = (k == "tree" && nextIgnore),
                                    inMiniBar = nowInMiniBar,
                                )
                            }
                        }
                    }
                    is JSONArray -> {
                        for (i in 0 until node.length()) {
                            walk(node.opt(i), ignoreEffectiveVisible, isDecorRoot = false, inMiniBar = inMiniBar)
                        }
                    }
                }
            }

            walk(treeJson.opt("data") ?: treeJson, ignoreEffectiveVisible = false, isDecorRoot = false, inMiniBar = false)

            if (hasFullscreenLyricView || visibleLyricTextCount >= 1) return true
            if (hasHomeChrome) return false
            if (hasPlayerContainer && (hasSeekBar || hasPlayControl || hasTimestamp)) return true
            return hasSeekBar && hasTimestamp && hasPlayControl
        }

        internal fun evaluateOnLyricOrPlayerScreen(
            foregroundPackage: String?,
            foregroundActivity: String?,
            artSeekTopActivity: ArtSeekTopActivity?,
            artSeekTreeHasPlayerOrLyric: Boolean,
        ): Boolean {
            if (!isSupportedMusicPackage(foregroundPackage)) return false
            if (isPlayerOrLyricActivityName(foregroundPackage, foregroundActivity)) return true
            if (isExplicitNonPlayerActivityName(foregroundActivity)) return false
            if (artSeekTopActivity != null && artSeekTopActivity.resumed &&
                isPlayerOrLyricActivityName(foregroundPackage, artSeekTopActivity.className)
            ) {
                return true
            }
            return artSeekTreeHasPlayerOrLyric
        }

        internal fun normalizeForMatch(raw: String): String =
            NON_ALNUM_REGEX.replace(raw.replace(TITLE_SUFFIX_REGEX, "").lowercase(), "")

        internal fun titlesMatchLoosely(candidate: String, expected: String): Boolean {
            val a = normalizeForMatch(candidate)
            val b = normalizeForMatch(expected)
            if (a.isEmpty() || b.isEmpty()) return false
            return a == b || a.contains(b) || b.contains(a)
        }

        /**
         * Scores a QQ Music `com.lyricengine.base.k` doc so original syllable-timed QRC docs
         * (`j=true`, `a=20`, `g=0` unwrapped) beat translations (`a=10`) and UI-wrapped copies (`g>0`).
         */
        private fun scoreQqLyricDoc(base: JSONObject): Int {
            var score = 0
            if (base.optBoolean("j", false)) score += 100
            when (base.optInt("a", 0)) {
                20 -> score += 50 // Original QRC
                10 -> score -= 20 // Translation / plain LRC
            }
            if (base.optInt("g", 0) == 0) score += 10
            return score
        }

        /**
         * Scans a depth-1 `query` result of `com.lyricengine.base.k` objects in `com.tencent.qqmusic`
         * and returns the `$addr` of the best document matching [expectedTitle].
         */
        internal fun findMatchingQqLyricDocAddr(
            queryJson: JSONObject,
            expectedTitle: String,
        ): String? {
            if (queryJson.has("ok") && !queryJson.optBoolean("ok", false)) return null
            val docs = ArrayList<JSONObject>()
            collectObjects(queryJson.opt("data"), docs)
            var bestAddr: String? = null
            var bestScore = Int.MIN_VALUE
            var fallbackAddr: String? = null
            for (doc in docs) {
                val base = doc.optJSONObject("fields") ?: doc
                val addr = doc.optString("\$addr", base.optString("\$addr", "")).trim()
                if (addr.isEmpty()) continue
                val docTitle = base.optString("b", "").trim()
                if (docTitle.isEmpty() || docTitle == "null") continue
                if (expectedTitle.isNotBlank() && titlesMatchLoosely(docTitle, expectedTitle)) {
                    val s = scoreQqLyricDoc(base)
                    if (s > bestScore) {
                        bestScore = s
                        bestAddr = addr
                    }
                }
                if (fallbackAddr == null && base.optBoolean("j", false)) {
                    fallbackAddr = addr
                }
            }
            if (bestAddr != null) return bestAddr
            return if (expectedTitle.isBlank()) fallbackAddr else null
        }

        /**
         * Parses a live-verified QQ Music `com.lyricengine.base.k` ArtSeek `query` or `dumpobj`
         * response into chronological [OrangeProtocol.MusicLyricLine] entries with REAL millisecond
         * QRC per-character karaoke syllable timings (`com.lyricengine.base.a`).
         */
        internal fun parseQqMusicFullQrcDoc(
            responseJson: JSONObject,
            expectedTitle: String = "",
            trackDurationMs: Long = 0L,
        ): List<OrangeProtocol.MusicLyricLine> {
            if (responseJson.has("ok") && !responseJson.optBoolean("ok", false)) return emptyList()
            val docs = ArrayList<JSONObject>()
            collectObjects(responseJson.opt("data") ?: responseJson, docs)
            if (docs.isEmpty()) return emptyList()

            val chosenDoc = selectBestQqLyricDoc(docs, expectedTitle) ?: return emptyList()
            val base = chosenDoc.optJSONObject("fields") ?: chosenDoc
            val eField = base.opt("e")
            val sentenceArr: JSONArray = when (eField) {
                is JSONArray -> eField
                is JSONObject -> eField.optJSONArray("array") ?: eField.optJSONArray("elements") ?: return emptyList()
                else -> base.optJSONArray("array") ?: return emptyList()
            }

            return parseQqSentenceArray(sentenceArr, trackDurationMs)
        }

        private fun selectBestQqLyricDoc(
            docs: List<JSONObject>,
            expectedTitle: String,
        ): JSONObject? {
            fun sentenceCount(doc: JSONObject): Int {
                val base = doc.optJSONObject("fields") ?: doc
                val eField = base.opt("e")
                return when (eField) {
                    is JSONArray -> eField.length()
                    is JSONObject -> eField.optJSONArray("array")?.length() ?: 0
                    else -> base.optJSONArray("array")?.length() ?: 0
                }
            }

            fun rank(doc: JSONObject): Pair<Int, Int> {
                val base = doc.optJSONObject("fields") ?: doc
                return scoreQqLyricDoc(base) to sentenceCount(doc)
            }

            val nonEmpty = docs.filter { sentenceCount(it) > 0 }
            if (nonEmpty.isEmpty()) return null

            if (expectedTitle.isNotBlank()) {
                val matched = nonEmpty.filter { doc ->
                    val base = doc.optJSONObject("fields") ?: doc
                    val docTitle = base.optString("b", "").trim()
                    docTitle.isNotEmpty() && docTitle != "null" && titlesMatchLoosely(docTitle, expectedTitle)
                }
                if (matched.isNotEmpty()) {
                    return matched.maxWithOrNull(compareBy({ rank(it).first }, { rank(it).second }))
                }
                // If only a single untitled doc exists (e.g. field-step dump of `e`), allow it;
                // if all docs explicitly carry a DIFFERENT song's title, reject stale cache!
                val untitled = nonEmpty.filter { doc ->
                    val base = doc.optJSONObject("fields") ?: doc
                    val t = base.optString("b", "").trim()
                    t.isEmpty() || t == "null"
                }
                return untitled.maxWithOrNull(compareBy({ rank(it).first }, { rank(it).second }))
            }

            return nonEmpty.maxWithOrNull(compareBy({ rank(it).first }, { rank(it).second }))
        }

        private data class ParsedSentenceRaw(
            val startMs: Long,
            val durMs: Int,
            val text: String,
            val syllables: List<OrangeProtocol.LyricSyllable>,
            val order: Int,
        )

        private fun parseQqSentenceArray(
            sentenceArr: JSONArray,
            trackDurationMs: Long,
        ): List<OrangeProtocol.MusicLyricLine> {
            val rawList = ArrayList<ParsedSentenceRaw>(sentenceArr.length())
            for (i in 0 until sentenceArr.length()) {
                val item = sentenceArr.optJSONObject(i) ?: continue
                val base = item.optJSONObject("fields") ?: item
                val text = base.optString("a", "").trim()
                if (text.isEmpty()) continue
                val startMs = base.optLong("b", -1L)
                if (startMs < 0L) continue
                val rawDur = base.optLong("c", 0L)
                val clipped = OrangeProtocol.truncateUtf8(text, OrangeProtocol.MAX_MUSIC_LYRIC_BYTES)
                if (clipped.isEmpty()) continue

                val durMs = when {
                    rawDur > 0L -> rawDur.coerceIn(300L, 60_000L).toInt()
                    else -> 0
                }
                val syls = parseQrcSyllables(
                    sylArray = base.optJSONArray("g"),
                    clippedText = clipped,
                    lineStartMs = startMs,
                    lineDurMs = if (durMs > 0) durMs else 4_000,
                )
                rawList += ParsedSentenceRaw(
                    startMs = startMs,
                    durMs = durMs,
                    text = clipped,
                    syllables = syls,
                    order = i,
                )
            }
            if (rawList.isEmpty()) return emptyList()

            val sorted = rawList.sortedWith(compareBy<ParsedSentenceRaw> { it.startMs }.thenBy { it.order })
            return sorted.mapIndexed { idx, s ->
                val resolvedDur = if (s.durMs > 0) {
                    s.durMs
                } else {
                    val nextStart = sorted.getOrNull(idx + 1)?.startMs
                    when {
                        nextStart != null && nextStart > s.startMs -> (nextStart - s.startMs).coerceIn(800L, 12_000L).toInt()
                        trackDurationMs > s.startMs -> (trackDurationMs - s.startMs).coerceIn(1_200L, 6_000L).toInt()
                        else -> 4_000
                    }
                }
                if (s.syllables.isNotEmpty()) {
                    OrangeProtocol.MusicLyricLine(
                        lineIndex = idx and 0xFFFF,
                        startMs = s.startMs,
                        durMs = resolvedDur,
                        text = s.text,
                        syllables = s.syllables,
                    )
                } else {
                    buildExpressiveSyllableLine(
                        lineIndex = idx,
                        startMs = s.startMs,
                        durMs = resolvedDur,
                        text = s.text,
                    )
                }
            }
        }

        /**
         * Maps QQ Music `com.lyricengine.base.a` (`a`=absStartMs, `b`=durMs, `c`=charStart, `d`=charEnd)
         * or `com.lyricengine.ui.base.a` (`mStartTime`, `mDuration`, `mStart`, `mEnd`) into protocol
         * [OrangeProtocol.LyricSyllable] spans bounded strictly within [clippedText] and [lineDurMs].
         */
        private fun parseQrcSyllables(
            sylArray: JSONArray?,
            clippedText: String,
            lineStartMs: Long,
            lineDurMs: Int,
        ): List<OrangeProtocol.LyricSyllable> {
            if (sylArray == null || sylArray.length() == 0) return emptyList()
            val maxChars = clippedText.length
            val parsed = ArrayList<OrangeProtocol.LyricSyllable>(
                sylArray.length().coerceAtMost(OrangeProtocol.MAX_LYRIC_SYLLABLES),
            )
            for (i in 0 until sylArray.length()) {
                if (parsed.size >= OrangeProtocol.MAX_LYRIC_SYLLABLES) break
                val raw = sylArray.optJSONObject(i) ?: continue
                val base = raw.optJSONObject("fields") ?: raw

                val charStart = if (base.has("mStart")) base.optInt("mStart", -1) else base.optInt("c", -1)
                val charEnd = if (base.has("mEnd")) base.optInt("mEnd", -1) else base.optInt("d", -1)
                val absStart = if (base.has("mStartTime")) base.optLong("mStartTime", -1L) else base.optLong("a", -1L)
                val rawDur = if (base.has("mDuration")) base.optInt("mDuration", -1) else base.optInt("b", -1)

                if (charStart < 0 || charStart >= maxChars || absStart < 0L || rawDur <= 0) continue
                val charLen = (if (charEnd > charStart) charEnd - charStart else 1)
                    .coerceAtMost(maxChars - charStart)
                if (charLen <= 0) continue

                val offsetMs = (absStart - lineStartMs).toInt().coerceIn(0, (lineDurMs - 1).coerceAtLeast(0))
                val maxDur = (lineDurMs - offsetMs).coerceAtLeast(1)
                val durMs = rawDur.coerceIn(1, maxDur)

                parsed += OrangeProtocol.LyricSyllable(
                    charStart = charStart,
                    charLen = charLen,
                    offsetMs = offsetMs,
                    durMs = durMs,
                )
            }
            return parsed.sortedBy { it.offsetMs }
        }

        /**
         * Parses unobfuscated QQ Music `com.lyricengine.ui.base.f` objects (`mText`, `mStartTime`,
         * `mDuration`, `mCharacterUIs`) into deduplicated, chronologically sorted lyric lines.
         */
        internal fun parseQqMusicUiLyricLines(
            queryJson: JSONObject,
            trackDurationMs: Long = 0L,
        ): List<OrangeProtocol.MusicLyricLine> {
            if (queryJson.has("ok") && !queryJson.optBoolean("ok", false)) return emptyList()
            val objects = ArrayList<JSONObject>()
            collectObjects(queryJson.opt("data"), objects)
            if (objects.isEmpty()) return emptyList()

            val seen = HashSet<Pair<Long, String>>()
            val rawList = ArrayList<ParsedSentenceRaw>(objects.size)
            for ((idx, obj) in objects.withIndex()) {
                val base = obj.optJSONObject("fields") ?: obj
                val text = base.optString("mText", "").trim()
                if (text.isEmpty()) continue
                val startMs = base.optLong("mStartTime", -1L)
                if (startMs < 0L) continue
                val clipped = OrangeProtocol.truncateUtf8(text, OrangeProtocol.MAX_MUSIC_LYRIC_BYTES)
                if (clipped.isEmpty() || !seen.add(startMs to clipped)) continue
                val rawDur = base.optLong("mDuration", 0L).coerceIn(0L, 60_000L).toInt()
                val syls = parseQrcSyllables(
                    sylArray = base.optJSONArray("mCharacterUIs"),
                    clippedText = clipped,
                    lineStartMs = startMs,
                    lineDurMs = if (rawDur > 0) rawDur else 4_000,
                )
                rawList += ParsedSentenceRaw(
                    startMs = startMs,
                    durMs = rawDur,
                    text = clipped,
                    syllables = syls,
                    order = idx,
                )
            }
            if (rawList.isEmpty()) return emptyList()

            val sorted = rawList.sortedWith(compareBy<ParsedSentenceRaw> { it.startMs }.thenBy { it.order })
            return sorted.mapIndexed { idx, s ->
                val dur = if (s.durMs > 0) {
                    s.durMs
                } else {
                    val nextStart = sorted.getOrNull(idx + 1)?.startMs
                    when {
                        nextStart != null && nextStart > s.startMs -> (nextStart - s.startMs).coerceIn(800L, 12_000L).toInt()
                        trackDurationMs > s.startMs -> (trackDurationMs - s.startMs).coerceIn(1_200L, 6_000L).toInt()
                        else -> 4_000
                    }
                }
                if (s.syllables.isNotEmpty()) {
                    OrangeProtocol.MusicLyricLine(
                        lineIndex = idx and 0xFFFF,
                        startMs = s.startMs,
                        durMs = dur,
                        text = s.text,
                        syllables = s.syllables,
                    )
                } else {
                    buildExpressiveSyllableLine(idx, s.startMs, dur, s.text)
                }
            }
        }

        private fun collectObjects(node: Any?, out: MutableList<JSONObject>) {
            when (node) {
                is JSONArray -> {
                    for (i in 0 until node.length()) {
                        collectObjects(node.opt(i), out)
                    }
                }
                is JSONObject -> {
                    if (node.has("items") || node.has("results")) {
                        collectObjects(node.opt("items"), out)
                        collectObjects(node.opt("results"), out)
                    } else {
                        out += node
                    }
                }
            }
        }

        internal fun parseNeteaseSearchSongId(body: String, title: String, artist: String): Long? {
            val root = runCatching { JSONObject(body) }.getOrNull() ?: return null
            val songs = root.optJSONObject("result")?.optJSONArray("songs") ?: return null
            var bestId: Long? = null
            var bestScore = -1
            for (i in 0 until songs.length()) {
                val song = songs.optJSONObject(i) ?: continue
                val id = song.optLong("id", 0L)
                if (id <= 0L) continue
                val name = song.optString("name", "")
                val artistsArr = song.optJSONArray("artists")
                val artistNames = buildString {
                    if (artistsArr != null) {
                        for (j in 0 until artistsArr.length()) {
                            append(artistsArr.optJSONObject(j)?.optString("name", "").orEmpty()).append(' ')
                        }
                    }
                }
                var score = 0
                if (titlesMatchLoosely(name, title)) score += 3
                if (artist.isNotBlank() && titlesMatchLoosely(artistNames, artist)) score += 2
                if (score > bestScore) {
                    bestScore = score
                    bestId = id
                }
            }
            return bestId
        }

        internal fun parseNeteaseLyricJson(body: String): String? {
            val root = runCatching { JSONObject(body) }.getOrNull() ?: return null
            val lrc = root.optJSONObject("lrc")?.optString("lyric", "").orEmpty().trim()
            return lrc.takeIf { it.isNotEmpty() && it != "null" }
        }

        internal fun parseQqSearchSongMid(body: String, title: String, artist: String): String? {
            val trimmed = body.trim().removePrefix("callback(").removeSuffix(")")
            val root = runCatching { JSONObject(trimmed) }.getOrNull() ?: return null
            val list = root.optJSONObject("data")?.optJSONObject("song")?.optJSONArray("list") ?: return null
            var bestMid: String? = null
            var bestScore = -1
            for (i in 0 until list.length()) {
                val song = list.optJSONObject(i) ?: continue
                val mid = song.optString("songmid", "").trim()
                if (mid.isEmpty()) continue
                val name = song.optString("songname", "")
                val singers = song.optJSONArray("singer")
                val singerNames = buildString {
                    if (singers != null) {
                        for (j in 0 until singers.length()) {
                            append(singers.optJSONObject(j)?.optString("name", "").orEmpty()).append(' ')
                        }
                    }
                }
                var score = 0
                if (titlesMatchLoosely(name, title)) score += 3
                if (artist.isNotBlank() && titlesMatchLoosely(singerNames, artist)) score += 2
                if (score > bestScore) {
                    bestScore = score
                    bestMid = mid
                }
            }
            return bestMid
        }

        internal fun parseQqOnlineLyricJson(body: String): String? {
            val trimmed = body.trim().removePrefix("MusicJsonCallback(").removeSuffix(")")
            val root = runCatching { JSONObject(trimmed) }.getOrNull() ?: return null
            val raw = root.optString("lyric", "").trim()
            if (raw.isEmpty() || raw == "null") return null
            return raw
                .replace("&apos;", "'")
                .replace("&quot;", "\"")
                .replace("&amp;", "&")
                .replace("&#10;", "\n")
                .replace("&#13;", "\r")
                .replace("&#32;", " ")
        }

        /**
         * Splits a Chinese/mixed lyric line into expressive per-character
         * [OrangeProtocol.LyricSyllable] timing spans capped at [OrangeProtocol.MAX_LYRIC_SYLLABLES] (32).
         * Final / phrase-ending characters receive naturally longer held durations while brief
         * internal spaces act as vocal breaths.
         */
        fun buildExpressiveSyllableLine(
            lineIndex: Int,
            startMs: Long,
            durMs: Int,
            text: String,
        ): OrangeProtocol.MusicLyricLine {
            val clipped = OrangeProtocol.truncateUtf8(text, OrangeProtocol.MAX_MUSIC_LYRIC_BYTES)
            val clampedDur = durMs.coerceIn(200, 60_000)
            val charCount = clipped.length.coerceAtMost(OrangeProtocol.MAX_LYRIC_SYLLABLES)
            if (charCount == 0) {
                return OrangeProtocol.MusicLyricLine(
                    lineIndex = lineIndex and 0xFFFF,
                    startMs = startMs,
                    durMs = clampedDur,
                    text = clipped,
                    syllables = emptyList(),
                )
            }

            // Locate last non-whitespace character index
            var lastSungIdx = charCount - 1
            while (lastSungIdx > 0 && clipped[lastSungIdx].isWhitespace()) {
                lastSungIdx--
            }
            var prevSungIdx = (lastSungIdx - 1).coerceAtLeast(0)
            while (prevSungIdx > 0 && clipped[prevSungIdx].isWhitespace()) {
                prevSungIdx--
            }

            val weights = FloatArray(charCount) { idx ->
                val ch = clipped[idx]
                when {
                    ch.isWhitespace() -> 0.45f
                    idx == lastSungIdx -> 2.10f
                    idx == prevSungIdx && lastSungIdx >= 2 -> 1.35f
                    idx + 1 < charCount && (clipped[idx + 1].isWhitespace() || clipped[idx + 1] in "，,、") -> 1.55f
                    ch in LIGHT_PARTICLES -> 0.85f
                    else -> 1.0f
                }
            }
            val weightSum = weights.sum().coerceAtLeast(0.1f)
            val usableTotal = (clampedDur * 0.94f).roundToInt().coerceAtLeast(charCount * 40)

            val syllables = ArrayList<OrangeProtocol.LyricSyllable>(charCount)
            var cursor = 0
            for (idx in 0 until charCount) {
                val remainingChars = charCount - idx
                val rawDur = if (idx == charCount - 1) {
                    (usableTotal - cursor).coerceAtLeast(60)
                } else {
                    val proposed = (usableTotal * (weights[idx] / weightSum)).roundToInt()
                    val maxAllowed = (usableTotal - cursor - (remainingChars - 1) * 40).coerceAtLeast(40)
                    proposed.coerceIn(40, maxAllowed)
                }
                val safeDur = rawDur.coerceAtMost((clampedDur - cursor).coerceAtLeast(0))
                syllables += OrangeProtocol.LyricSyllable(
                    charStart = idx,
                    charLen = 1,
                    offsetMs = cursor,
                    durMs = safeDur,
                )
                cursor += safeDur
            }

            return OrangeProtocol.MusicLyricLine(
                lineIndex = lineIndex and 0xFFFF,
                startMs = startMs,
                durMs = clampedDur,
                text = clipped,
                syllables = syllables,
            )
        }

        internal fun parseQqMusicLyricFromTree(treeJson: JSONObject): String? {
            if (treeJson.has("ok") && !treeJson.optBoolean("ok", false)) return null
            val prioritized = ArrayList<String>()
            val fallback = ArrayList<String>()
            walkQqTreeForLyrics(
                node = treeJson.opt("data") ?: treeJson,
                inLyricSubtree = false,
                ignoreEffectiveVisible = false,
                isDecorRoot = false,
                prioritized = prioritized,
                fallback = fallback,
            )
            return prioritized.firstOrNull() ?: fallback.firstOrNull()
        }

        private fun walkQqTreeForLyrics(
            node: Any?,
            inLyricSubtree: Boolean,
            ignoreEffectiveVisible: Boolean,
            isDecorRoot: Boolean,
            prioritized: MutableList<String>,
            fallback: MutableList<String>,
        ) {
            if (node == null || prioritized.size >= 8) return
            when (node) {
                is JSONObject -> {
                    val isRootEnvelope = node.has("tree") && node.optJSONObject("tree") != null
                    val nextIgnore = if (isRootEnvelope) {
                        ignoreEffectiveVisible || AmapNavCollector.isWindowEffectivelyHidden(node)
                    } else if (!ignoreEffectiveVisible &&
                        node.optString("className", "").endsWith("DecorView") &&
                        node.has("effectiveVisible") &&
                        !node.optBoolean("effectiveVisible", true)
                    ) {
                        true
                    } else {
                        ignoreEffectiveVisible
                    }
                    val decorRoot = isDecorRoot ||
                        (nextIgnore && node.optString("className", "").endsWith("DecorView"))

                    if (!isRootEnvelope && !AmapNavCollector.isNodeVisible(node, nextIgnore, decorRoot)) return

                    val cls = node.optString("className", "")
                    val isLyricNode = inLyricSubtree ||
                        cls.contains("Lyric", ignoreCase = true) ||
                        cls.contains("Lrc", ignoreCase = true) ||
                        cls.contains("Karaoke", ignoreCase = true)

                    for (key in listOf("text", "desc", "contentDescription")) {
                        val s = node.optString(key, "").trim()
                        if (isValidLyricCandidate(s)) {
                            if (isLyricNode) {
                                if (s !in prioritized) prioritized += s
                            } else if (fallback.size < 12 && s !in fallback) {
                                fallback += s
                            }
                        }
                    }

                    for (childKey in listOf("roots", "tree", "children")) {
                        if (node.has(childKey)) {
                            walkQqTreeForLyrics(
                                node = node.opt(childKey),
                                inLyricSubtree = isLyricNode,
                                ignoreEffectiveVisible = nextIgnore,
                                isDecorRoot = (childKey == "tree" && nextIgnore),
                                prioritized = prioritized,
                                fallback = fallback,
                            )
                        }
                    }
                }
                is JSONArray -> {
                    for (i in 0 until node.length()) {
                        walkQqTreeForLyrics(
                            node = node.opt(i),
                            inLyricSubtree = inLyricSubtree,
                            ignoreEffectiveVisible = ignoreEffectiveVisible,
                            isDecorRoot = false,
                            prioritized = prioritized,
                            fallback = fallback,
                        )
                    }
                }
            }
        }

        internal fun parseQqMusicLyricFromQuery(queryJson: JSONObject): String? {
            if (queryJson.has("ok") && !queryJson.optBoolean("ok", false)) return null
            return findLyricStringInDump(queryJson.opt("data"))
        }

        private fun findLyricStringInDump(node: Any?): String? {
            when (node) {
                is JSONObject -> {
                    val fields = node.optJSONObject("fields")
                    if (fields != null) {
                        val hit = findLyricStringInDump(fields)
                        if (hit != null) return hit
                    }
                    for (key in QUERY_LYRIC_KEYS) {
                        val s = node.optString(key, "").trim()
                        if (isValidLyricCandidate(s)) return s
                    }
                    for (wrapKey in listOf("items", "results", "value")) {
                        if (node.has(wrapKey)) {
                            val hit = findLyricStringInDump(node.opt(wrapKey))
                            if (hit != null) return hit
                        }
                    }
                }
                is JSONArray -> {
                    for (i in 0 until node.length()) {
                        val hit = findLyricStringInDump(node.opt(i))
                        if (hit != null) return hit
                    }
                }
            }
            return null
        }

        internal fun isValidLyricCandidate(raw: String): Boolean {
            val s = raw.trim()
            if (s.length !in 2..40) return false
            if (s in UI_CHROME_LABELS || s in HOME_CHROME_TEXTS) return false
            if (s.endsWith("按钮") || s.startsWith("搜索")) return false
            if (TIMESTAMP_REGEX.matches(s) || PURE_NUMBER_REGEX.matches(s)) return false
            return true
        }

        internal fun extractMediaSubtitleLyric(
            subtitle: String,
            title: String,
            artist: String,
            album: String,
        ): String? {
            val s = subtitle.trim()
            if (!isValidLyricCandidate(s)) return null
            val norm = s.lowercase()
            if (norm == title.trim().lowercase() ||
                norm == artist.trim().lowercase() ||
                (album.isNotBlank() && norm == album.trim().lowercase())
            ) {
                return null
            }
            return s
        }

        private data class TimedRawLine(
            val startMs: Long,
            val text: String,
            val order: Int,
        )

        /**
         * Parses standard synced LRC text (`[mm:ss.xx] lyric text`) into chronologically sorted
         * [OrangeProtocol.MusicLyricLine] entries with exact consecutive durations and expressive
         * per-character karaoke syllable timings.
         */
        fun parseLrcLyrics(
            rawLrc: String,
            trackDurationMs: Long = 0L,
        ): List<OrangeProtocol.MusicLyricLine> {
            if (rawLrc.isBlank()) return emptyList()

            val rawTimed = ArrayList<TimedRawLine>()
            var orderSeq = 0
            for (rawLine in rawLrc.lineSequence()) {
                val trimmed = rawLine.trim()
                if (trimmed.isEmpty()) continue
                if (LRC_METADATA_TAG_REGEX.matches(trimmed) && !LRC_TIMESTAMP_REGEX.containsMatchIn(trimmed)) {
                    continue
                }
                val matches = LRC_TIMESTAMP_REGEX.findAll(trimmed).toList()
                if (matches.isEmpty()) continue

                val lyricText = trimmed.replace(LRC_TIMESTAMP_REGEX, "").trim()
                for (m in matches) {
                    val mins = m.groupValues[1].toLongOrNull() ?: continue
                    val secs = m.groupValues[2].toLongOrNull() ?: continue
                    val fracStr = m.groupValues[3]
                    val millis = when (fracStr.length) {
                        0 -> 0L
                        1 -> (fracStr.toLongOrNull() ?: 0L) * 100L
                        2 -> (fracStr.toLongOrNull() ?: 0L) * 10L
                        else -> fracStr.take(3).toLongOrNull() ?: 0L
                    }
                    val startMs = mins * 60_000L + secs * 1_000L + millis
                    rawTimed += TimedRawLine(startMs = startMs, text = lyricText, order = orderSeq++)
                }
            }

            if (rawTimed.isEmpty()) return emptyList()

            val sortedAll = rawTimed.sortedWith(compareBy<TimedRawLine> { it.startMs }.thenBy { it.order })
            val nonBlank = sortedAll.filter { it.text.isNotBlank() }
            if (nonBlank.isEmpty()) return emptyList()

            val result = ArrayList<OrangeProtocol.MusicLyricLine>(nonBlank.size)
            for (idx in nonBlank.indices) {
                val cur = nonBlank[idx]
                // Next strictly greater timestamp across all markers (including blank end-markers)
                val nextMarkerMs = sortedAll.firstOrNull { it.startMs > cur.startMs }?.startMs
                val rawDur = when {
                    nextMarkerMs != null -> (nextMarkerMs - cur.startMs).coerceIn(800L, 12_000L)
                    trackDurationMs > cur.startMs -> (trackDurationMs - cur.startMs).coerceIn(1_200L, 6_000L)
                    else -> 4_000L
                }
                result += buildExpressiveSyllableLine(
                    lineIndex = idx,
                    startMs = cur.startMs,
                    durMs = rawDur.toInt(),
                    text = cur.text,
                )
            }
            return result
        }

        internal fun activeLyricIndexAt(
            lines: List<OrangeProtocol.MusicLyricLine>,
            posMs: Long,
        ): Int {
            if (lines.isEmpty()) return 0
            var slot = 0
            for (i in lines.indices) {
                if (lines[i].startMs <= posMs) {
                    slot = i
                } else {
                    break
                }
            }
            return slot
        }

        internal fun buildTrackCacheKey(title: String, artist: String): String =
            "${title.trim().lowercase()}||${artist.trim().lowercase()}"

        /**
         * Extracts a live status-bar lyric candidate from active notifications for the playing
         * music package, ignoring notifications that only repeat the song title or artist name.
         */
        internal fun extractNotificationLyric(
            notifications: List<CapturedNotification>,
            title: String,
            artist: String,
        ): String? {
            if (notifications.isEmpty()) return null
            val normTitle = title.trim().lowercase()
            val normArtist = artist.trim().lowercase()

            fun isMetaDuplicate(candidate: String): Boolean {
                val norm = candidate.trim().lowercase()
                if (norm.isEmpty()) return true
                if (norm == normTitle || norm == normArtist) return true
                if (normTitle.isNotEmpty() && normArtist.isNotEmpty()) {
                    if (norm == "$normTitle - $normArtist" ||
                        norm == "$normArtist - $normTitle" ||
                        norm == "$normTitle · $normArtist" ||
                        norm == "$normArtist · $normTitle" ||
                        norm == "$normTitle-$normArtist" ||
                        norm == "$normArtist-$normTitle"
                    ) {
                        return true
                    }
                }
                return false
            }

            fun isAcceptable(candidate: String): Boolean {
                val s = candidate.trim()
                if (s.length !in 2..64) return false
                if (s in UI_CHROME_LABELS || s in HOME_CHROME_TEXTS) return false
                if (TIMESTAMP_REGEX.matches(s) || PURE_NUMBER_REGEX.matches(s)) return false
                if (isMetaDuplicate(s)) return false
                return true
            }

            // 1. Prefer status-bar tickerText (Meizu/MIUI/HyperOS/QQ Music/NetEase status-bar lyrics)
            for (n in notifications) {
                if (isAcceptable(n.tickerText)) return n.tickerText.trim()
            }
            // 2. Fallback to notification text / bigText / title if distinct from track metadata
            for (n in notifications) {
                for (field in listOf(n.text, n.bigText, n.title)) {
                    val firstLine = field.lineSequence().map { it.trim() }.firstOrNull { it.isNotEmpty() }.orEmpty()
                    if (isAcceptable(firstLine)) return firstLine
                }
            }
            return null
        }

        internal val DEMO_TRACKS = listOf(
            DemoTrack(
                title = "晴天",
                artist = "周杰伦",
                durationMs = 269_000L,
                initialPosMs = 28_500L,
                loopEndMs = 59_200L,
                lines = listOf(
                    DemoLine(28_500L, 2_600, "故事的小黄花"),
                    DemoLine(31_600L, 3_100, "从出生那年就飘着"),
                    DemoLine(35_200L, 2_600, "童年的荡秋千"),
                    DemoLine(38_300L, 3_200, "随记忆一直晃到现在"),
                    DemoLine(42_100L, 3_600, "为你翘课的那一天"),
                    DemoLine(46_200L, 3_200, "花落的那一天"),
                    DemoLine(50_100L, 3_300, "教室的那一间"),
                    DemoLine(54_300L, 4_200, "刮风这天我试过握着你手"),
                ),
            ),
            DemoTrack(
                title = "富士山下",
                artist = "陈奕迅",
                durationMs = 259_000L,
                initialPosMs = 19_200L,
                loopEndMs = 54_800L,
                lines = listOf(
                    DemoLine(19_200L, 3_500, "拦路雨偏似雪花"),
                    DemoLine(23_200L, 3_300, "饮泣的你冻吗"),
                    DemoLine(27_200L, 3_900, "这风褛我给你磨到有襟花"),
                    DemoLine(31_600L, 3_600, "连调了职也不怕"),
                    DemoLine(35_900L, 3_500, "怎么始终牵挂"),
                    DemoLine(40_200L, 4_100, "苦心选中今天想车你回家"),
                    DemoLine(44_800L, 3_900, "谁都只得那双手"),
                    DemoLine(49_500L, 4_400, "靠拥抱亦难任你拥有"),
                ),
            ),
            DemoTrack(
                title = "兰亭序",
                artist = "周杰伦",
                durationMs = 253_000L,
                initialPosMs = 22_000L,
                loopEndMs = 55_600L,
                lines = listOf(
                    DemoLine(22_000L, 3_900, "兰亭临帖 行书如行云流水"),
                    DemoLine(26_400L, 3_900, "月下门推 心细如你脚步碎"),
                    DemoLine(30_800L, 4_300, "忙不迭 千年碑易拓却难拓你的美"),
                    DemoLine(35_600L, 3_400, "真迹绝 真心能给谁"),
                    DemoLine(39_500L, 3_800, "牧笛横吹 黄酒小菜有几碟"),
                    DemoLine(43_800L, 3_800, "夕阳余晖 如你的羞怯似醉"),
                    DemoLine(48_100L, 4_200, "摹本易写 而墨香不退与你同留余味"),
                    DemoLine(52_700L, 2_600, "一行朱砂 到底圈了谁"),
                ),
            ),
        )
    }
}
