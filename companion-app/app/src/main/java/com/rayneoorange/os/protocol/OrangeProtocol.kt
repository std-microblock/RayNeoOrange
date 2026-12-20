package com.rayneoorange.os.protocol

import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.charset.CodingErrorAction

/**
 * Bit-identical Kotlin mirror of the Rust `orange-protocol` crate
 * (`RayNeoOrange/crates/orange-protocol/src/`).
 *
 * Wire conventions:
 * - Leading version byte = `0x01` ([PROTOCOL_VERSION]), never collides with legacy protobuf (`0x08`).
 * - All multi-byte primitives (`u16`, `i16`, `u32`, `i32`, IEEE-754 `f32`) are little-endian.
 * - Booleans are `0x00` (`false`) / `0x01` (`true`); any other byte throws [ProtoException].
 * - Strings & byte slices are `u16 LE` byte-length prefixed raw UTF-8 (no NUL terminator).
 * - Lists (`route`, `buildings`, `pois`, `syllables`) are `u8` count prefixed packed elements.
 * - Every encoded packet is bounded to <= [MAX_PAYLOAD_BYTES] (480 B).
 */
object OrangeProtocol {
    const val PROTOCOL_VERSION: Int = 0x01
    const val MAX_PAYLOAD_BYTES: Int = 480

    // RNLink Business channel IDs
    const val CHANNEL_SYSTEM: Int = 0x0F
    const val CHANNEL_NOTIFY: Int = 0x15
    const val CHANNEL_APP: Int = 0xF1

    // Sub-app tags on CHANNEL_APP (0xF1)
    const val APP_TAG_NAV: Int = 0x01
    const val APP_TAG_MUSIC: Int = 0x02
    const val APP_TAG_READER: Int = 0x03

    // Glasses active_app IDs matching Rust `orange-app-sdk::AppId`
    const val APP_ID_HUB: Int = 0
    const val APP_ID_NAV: Int = 1
    const val APP_ID_READER: Int = 2
    const val APP_ID_MUSIC: Int = 3
    const val APP_ID_SETTINGS: Int = 4

    // Wire unit limits matching Rust `orange-shell` / `orange-app-sdk`
    const val MAX_BRIGHTNESS_WIRE: Int = 255
    const val DEFAULT_BRIGHTNESS_WIRE: Int = 210 // ~82%
    const val MAX_PARALLAX_PCT: Int = 160
    const val DEFAULT_PARALLAX_PCT: Int = 100 // 1.0x standard stereo depth
    const val TAP_SENSITIVITY_LOW: Int = 0
    const val TAP_SENSITIVITY_MEDIUM: Int = 1
    const val TAP_SENSITIVITY_HIGH: Int = 2
    const val MIN_WAKE_ANGLE_DEG: Int = 12
    const val MAX_WAKE_ANGLE_DEG: Int = 32
    const val DEFAULT_WAKE_ANGLE_DEG: Int = 19

    // SystemMessage tags (0x0F)
    const val TAG_SYS_CLOCK_SYNC: Int = 0x01
    const val TAG_SYS_PHONE_STATE: Int = 0x02
    const val TAG_SYS_SETTINGS_SYNC: Int = 0x03
    const val TAG_SYS_HANDOFF_CMD: Int = 0x04
    const val TAG_SYS_GLASSES_STATUS: Int = 0x05

    // NotifyMessage tags (0x15)
    const val TAG_NOTIFY_TOAST: Int = 0x01
    const val TAG_NOTIFY_DISMISS: Int = 0x02

    // NavMessage tags (0xF1 / 0x01)
    const val TAG_NAV_SUMMARY: Int = 0x01
    const val TAG_NAV_VECTOR_FRAME: Int = 0x02
    const val TAG_NAV_STOP: Int = 0x03

    // MusicMessage tags (0xF1 / 0x02)
    const val TAG_MUSIC_META: Int = 0x01
    const val TAG_MUSIC_LYRIC_LINE: Int = 0x02
    const val TAG_MUSIC_CLEAR_LYRICS: Int = 0x03
    const val TAG_MUSIC_CONTROL: Int = 0x04
    const val TAG_MUSIC_STYLE_CONFIG: Int = 0x05

    // MusicStyleConfig wire flag bits
    const val MUSIC_STYLE_FLAG_BOLD_FONT: Int = 0x01
    const val MUSIC_STYLE_FLAG_SHOW_CONTROLS: Int = 0x02
    const val MUSIC_STYLE_FLAG_SHOW_HEADER: Int = 0x04

    // Optional 16x16 1-bit MSB-first app icon bitmap size on NotificationToast
    const val NOTIFY_ICON_16X16_BYTES: Int = 32

    // MusicControl sub-tags
    const val CTRL_MUSIC_TOGGLE_PLAY: Int = 0x01
    const val CTRL_MUSIC_NEXT: Int = 0x02
    const val CTRL_MUSIC_PREV: Int = 0x03
    const val CTRL_MUSIC_VOLUME_DELTA: Int = 0x04

    // ReaderMessage tags (0xF1 / 0x03)
    const val TAG_READER_META: Int = 0x01
    const val TAG_READER_CHUNK: Int = 0x02
    const val TAG_READER_PROGRESS: Int = 0x03
    const val TAG_READER_REQUEST_CHUNK: Int = 0x04

    // Fixed capacity limits matching Rust heapless containers
    const val MAX_NOTIFY_SENDER_BYTES: Int = 40
    const val MAX_NOTIFY_PREVIEW_BYTES: Int = 128
    const val MAX_NAV_ROAD_BYTES: Int = 48
    const val MAX_NAV_ETA_BYTES: Int = 32
    const val MAX_NAV_POI_NAME_BYTES: Int = 24
    const val MAX_ROUTE_POINTS: Int = 24
    const val MAX_BUILDINGS: Int = 20
    const val MAX_POIS: Int = 4
    const val MAX_MUSIC_TITLE_BYTES: Int = 64
    const val MAX_MUSIC_ARTIST_BYTES: Int = 48
    const val MAX_MUSIC_LYRIC_BYTES: Int = 96
    const val MAX_LYRIC_SYLLABLES: Int = 32
    const val MAX_READER_TITLE_BYTES: Int = 64
    const val MAX_READER_CHAPTER_BYTES: Int = 48
    const val MAX_READER_CHUNK_BYTES: Int = 360

    enum class ErrorKind {
        BUFFER_TOO_SMALL,
        UNEXPECTED_EOF,
        INVALID_TAG,
        INVALID_UTF8,
        UNSUPPORTED_VERSION,
    }

    class ProtoException(
        val kind: ErrorKind,
        message: String = kind.name,
    ) : IllegalArgumentException(message)

    /**
     * Converts UI brightness percentage (`0..=100%`) to glasses wire luminance (`0..=255`).
     */
    fun brightnessPctToWire(pct: Int): Int =
        ((pct.coerceIn(0, 100) * MAX_BRIGHTNESS_WIRE) + 50) / 100

    /**
     * Converts glasses wire luminance (`0..=255`) to rounded UI percentage (`0..=100%`),
     * matching Rust `orange-app-settings::SettingsApp::brightness_to_pct`.
     */
    fun brightnessWireToPct(wire: Int): Int =
        ((wire.coerceIn(0, MAX_BRIGHTNESS_WIRE) * 100) + 127) / MAX_BRIGHTNESS_WIRE

    /**
     * Safely decodes an inbound `CHANNEL_SYSTEM (0x0F)` `SettingsSync` payload from glasses,
     * clamping fields to hardware bounds, or returns `null` if the payload is not a valid `SettingsSync`.
     */
    fun decodeSettingsSync(payload: ByteArray): SettingsSync? {
        if (payload.size < 9) return null
        val decoded = runCatching { SystemMessage.decode(payload) }.getOrNull() ?: return null
        val settings = (decoded as? SystemMessage.Settings)?.settings ?: return null
        return settings.copy(
            distancePreset = settings.distancePreset.coerceIn(0, 2),
            brightness = settings.brightness.coerceIn(0, MAX_BRIGHTNESS_WIRE),
            parallaxPct = settings.parallaxPct.coerceIn(0, MAX_PARALLAX_PCT),
            tapSensitivity = settings.tapSensitivity.coerceIn(TAP_SENSITIVITY_LOW, TAP_SENSITIVITY_HIGH),
            wakeAngleDeg = settings.wakeAngleDeg.coerceIn(MIN_WAKE_ANGLE_DEG, MAX_WAKE_ANGLE_DEG),
        )
    }

    /**
     * Safely truncate [text] so its UTF-8 encoding is at most [maxBytes] bytes without
     * splitting any multi-byte character or UTF-16 surrogate pair.
     */
    fun truncateUtf8(text: String, maxBytes: Int): String {
        if (maxBytes <= 0 || text.isEmpty()) return ""
        val raw = text.toByteArray(Charsets.UTF_8)
        if (raw.size <= maxBytes) return text

        val sb = StringBuilder()
        var used = 0
        var idx = 0
        while (idx < text.length) {
            val cp = text.codePointAt(idx)
            val charBytes = when {
                cp <= 0x7F -> 1
                cp <= 0x7FF -> 2
                cp <= 0xFFFF -> 3
                else -> 4
            }
            if (used + charBytes > maxBytes) break
            sb.appendCodePoint(cp)
            used += charBytes
            idx += Character.charCount(cp)
        }
        return sb.toString()
    }

    // -------------------------------------------------------------------------
    // Little-endian wire writer & reader
    // -------------------------------------------------------------------------

    class WireWriter(initialCapacity: Int = 64) {
        private val out = ByteArrayOutputStream(initialCapacity)

        fun writeU8(value: Int) {
            out.write(value and 0xFF)
        }

        fun writeI8(value: Int) {
            out.write(value and 0xFF)
        }

        fun writeBool(value: Boolean) {
            out.write(if (value) 1 else 0)
        }

        fun writeU16(value: Int) {
            out.write(value and 0xFF)
            out.write((value ushr 8) and 0xFF)
        }

        fun writeI16(value: Int) {
            writeU16(value)
        }

        fun writeU32(value: Long) {
            out.write((value and 0xFFL).toInt())
            out.write(((value ushr 8) and 0xFFL).toInt())
            out.write(((value ushr 16) and 0xFFL).toInt())
            out.write(((value ushr 24) and 0xFFL).toInt())
        }

        fun writeU32(value: Int) = writeU32(value.toLong() and 0xFFFFFFFFL)

        fun writeI32(value: Int) = writeU32(value.toLong())

        fun writeF32(value: Float) = writeI32(java.lang.Float.floatToRawIntBits(value))

        fun writeRaw(bytes: ByteArray) {
            out.write(bytes)
        }

        fun writeBytes(bytes: ByteArray) {
            if (bytes.size > 0xFFFF) {
                throw ProtoException(ErrorKind.BUFFER_TOO_SMALL, "Byte slice too large: ${bytes.size}")
            }
            writeU16(bytes.size)
            out.write(bytes)
        }

        fun writeStr(value: String, maxBytes: Int) {
            val clipped = truncateUtf8(value, maxBytes)
            writeBytes(clipped.toByteArray(Charsets.UTF_8))
        }

        fun toByteArray(): ByteArray {
            val bytes = out.toByteArray()
            if (bytes.size > MAX_PAYLOAD_BYTES) {
                throw ProtoException(
                    ErrorKind.BUFFER_TOO_SMALL,
                    "Encoded payload ${bytes.size}B exceeds MAX_PAYLOAD_BYTES ($MAX_PAYLOAD_BYTES)",
                )
            }
            return bytes
        }
    }

    class WireReader(private val buf: ByteArray) {
        var pos: Int = 0
            private set

        val remaining: Int get() = buf.size - pos
        val isEmpty: Boolean get() = pos >= buf.size

        fun readExact(len: Int): ByteArray {
            if (len < 0 || pos + len > buf.size) {
                throw ProtoException(ErrorKind.UNEXPECTED_EOF, "Need $len bytes at pos=$pos/${buf.size}")
            }
            val slice = buf.copyOfRange(pos, pos + len)
            pos += len
            return slice
        }

        fun readU8(): Int {
            if (pos >= buf.size) throw ProtoException(ErrorKind.UNEXPECTED_EOF)
            return buf[pos++].toInt() and 0xFF
        }

        fun readI8(): Int = readU8().toByte().toInt()

        fun readBool(): Boolean = when (val b = readU8()) {
            0 -> false
            1 -> true
            else -> throw ProtoException(ErrorKind.INVALID_TAG, "Invalid boolean byte: $b")
        }

        fun readU16(): Int {
            val b0 = readU8()
            val b1 = readU8()
            return b0 or (b1 shl 8)
        }

        fun readI16(): Int = readU16().toShort().toInt()

        fun readU32(): Long {
            val b0 = readU8().toLong()
            val b1 = readU8().toLong()
            val b2 = readU8().toLong()
            val b3 = readU8().toLong()
            return b0 or (b1 shl 8) or (b2 shl 16) or (b3 shl 24)
        }

        fun readI32(): Int = readU32().toInt()

        fun readF32(): Float = java.lang.Float.intBitsToFloat(readI32())

        fun readBytes(): ByteArray {
            val len = readU16()
            return readExact(len)
        }

        fun readStr(maxBytes: Int): String {
            val raw = readBytes()
            if (raw.size > maxBytes) {
                throw ProtoException(ErrorKind.BUFFER_TOO_SMALL, "String ${raw.size}B exceeds max $maxBytes")
            }
            val decoder = Charsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT)
            return try {
                decoder.decode(ByteBuffer.wrap(raw)).toString()
            } catch (e: Exception) {
                throw ProtoException(ErrorKind.INVALID_UTF8, "Invalid UTF-8 bytes: ${e.message}")
            }
        }
    }

    // -------------------------------------------------------------------------
    // CHANNEL_SYSTEM (0x0F)
    // -------------------------------------------------------------------------

    enum class WakeMode(val wireValue: Int) {
        OFF(0),
        HEAD_UP(1),
        HEAD_DOWN(2);

        companion object {
            fun fromWire(v: Int): WakeMode =
                entries.firstOrNull { it.wireValue == v }
                    ?: throw ProtoException(ErrorKind.INVALID_TAG, "Unknown WakeMode=$v")
        }
    }

    enum class HandoffCmd(val wireValue: Int) {
        START_NAV(0),
        START_MUSIC(1),
        START_READER(2),
        WAKE_HOME(3),
        PAUSE_BY_PHONE_WAKE(4),
        STOP_PROJECTION(5);

        companion object {
            fun fromWire(v: Int): HandoffCmd =
                entries.firstOrNull { it.wireValue == v }
                    ?: throw ProtoException(ErrorKind.INVALID_TAG, "Unknown HandoffCmd=$v")
        }
    }

    data class ClockSync(
        val year: Int,
        val month: Int,
        val day: Int,
        val weekday: Int,
        val hour: Int,
        val minute: Int,
        val second: Int,
    )

    data class PhoneState(
        val batteryPct: Int,
        val charging: Boolean,
        val screenOn: Boolean,
        val rssiDbm: Int,
    )

    data class SettingsSync(
        val wakeMode: WakeMode = WakeMode.HEAD_UP,
        val distancePreset: Int = 1, // 0=1.5m, 1=2.5m, 2=5.0m
        val brightness: Int = DEFAULT_BRIGHTNESS_WIRE, // 0..255 hardware luminance (~82%)
        val parallaxPct: Int = DEFAULT_PARALLAX_PCT, // 0..160 (100 = 1.0x standard depth)
        val lightHome: Boolean = true,
        val tapSensitivity: Int = TAP_SENSITIVITY_MEDIUM, // 0=Low, 1=Medium, 2=High
        val wakeAngleDeg: Int = DEFAULT_WAKE_ANGLE_DEG, // 12..32
        val debugHud: Boolean = false, // optional wire byte 10: top-left FPS/GPU/Atlas/IMU debug HUD
    )

    data class GlassesStatus(
        val screenOn: Boolean = false,
        val activeApp: Int = APP_ID_HUB, // 0=Hub, 1=Nav, 2=Reader, 3=Music, 4=Settings
        val batLeft: Int = 0,
        val batRight: Int = 0,
        val worn: Boolean = false,
        val handoffActive: Boolean = false,
        val fpsX10: Int = 0,
    ) {
        val activeAppLabel: String
            get() = when (activeApp) {
                APP_ID_HUB -> "主桌面 (Hub)"
                APP_ID_NAV -> "3D 导航"
                APP_ID_READER -> "阅读"
                APP_ID_MUSIC -> "QQ 音乐"
                APP_ID_SETTINGS -> "系统设置"
                else -> "应用 #$activeApp"
            }
    }

    sealed class SystemMessage {
        data class Clock(val clock: ClockSync) : SystemMessage()
        data class Phone(val state: PhoneState) : SystemMessage()
        data class Settings(val settings: SettingsSync) : SystemMessage()
        data class Handoff(val cmd: HandoffCmd) : SystemMessage()
        data class Status(val status: GlassesStatus) : SystemMessage()

        fun encode(): ByteArray {
            val w = WireWriter(16)
            w.writeU8(PROTOCOL_VERSION)
            when (this) {
                is Clock -> {
                    w.writeU8(TAG_SYS_CLOCK_SYNC)
                    w.writeU16(clock.year)
                    w.writeU8(clock.month)
                    w.writeU8(clock.day)
                    w.writeU8(clock.weekday)
                    w.writeU8(clock.hour)
                    w.writeU8(clock.minute)
                    w.writeU8(clock.second)
                }
                is Phone -> {
                    w.writeU8(TAG_SYS_PHONE_STATE)
                    w.writeU8(state.batteryPct.coerceIn(0, 100))
                    w.writeBool(state.charging)
                    w.writeBool(state.screenOn)
                    w.writeI8(state.rssiDbm.coerceIn(-128, 127))
                }
                is Settings -> {
                    w.writeU8(TAG_SYS_SETTINGS_SYNC)
                    w.writeU8(settings.wakeMode.wireValue)
                    w.writeU8(settings.distancePreset.coerceIn(0, 2))
                    w.writeU8(settings.brightness.coerceIn(0, MAX_BRIGHTNESS_WIRE))
                    w.writeU8(settings.parallaxPct.coerceIn(0, MAX_PARALLAX_PCT))
                    w.writeBool(settings.lightHome)
                    w.writeU8(settings.tapSensitivity.coerceIn(TAP_SENSITIVITY_LOW, TAP_SENSITIVITY_HIGH))
                    w.writeU8(settings.wakeAngleDeg.coerceIn(MIN_WAKE_ANGLE_DEG, MAX_WAKE_ANGLE_DEG))
                    w.writeBool(settings.debugHud)
                }
                is Handoff -> {
                    w.writeU8(TAG_SYS_HANDOFF_CMD)
                    w.writeU8(cmd.wireValue)
                }
                is Status -> {
                    w.writeU8(TAG_SYS_GLASSES_STATUS)
                    w.writeBool(status.screenOn)
                    w.writeU8(status.activeApp)
                    w.writeU8(status.batLeft)
                    w.writeU8(status.batRight)
                    w.writeBool(status.worn)
                    w.writeBool(status.handoffActive)
                    w.writeU16(status.fpsX10)
                }
            }
            return w.toByteArray()
        }

        companion object {
            fun decode(buf: ByteArray): SystemMessage {
                val r = WireReader(buf)
                val ver = r.readU8()
                if (ver != PROTOCOL_VERSION) {
                    throw ProtoException(ErrorKind.UNSUPPORTED_VERSION, "System version=$ver")
                }
                return when (val tag = r.readU8()) {
                    TAG_SYS_CLOCK_SYNC -> Clock(
                        ClockSync(
                            year = r.readU16(),
                            month = r.readU8(),
                            day = r.readU8(),
                            weekday = r.readU8(),
                            hour = r.readU8(),
                            minute = r.readU8(),
                            second = r.readU8(),
                        ),
                    )
                    TAG_SYS_PHONE_STATE -> Phone(
                        PhoneState(
                            batteryPct = r.readU8(),
                            charging = r.readBool(),
                            screenOn = r.readBool(),
                            rssiDbm = r.readI8(),
                        ),
                    )
                    TAG_SYS_SETTINGS_SYNC -> Settings(
                        SettingsSync(
                            wakeMode = WakeMode.fromWire(r.readU8()),
                            distancePreset = r.readU8(),
                            brightness = r.readU8(),
                            parallaxPct = r.readU8(),
                            lightHome = r.readBool(),
                            tapSensitivity = r.readU8(),
                            wakeAngleDeg = r.readU8(),
                            debugHud = if (r.remaining > 0) r.readBool() else false,
                        ),
                    )
                    TAG_SYS_HANDOFF_CMD -> Handoff(HandoffCmd.fromWire(r.readU8()))
                    TAG_SYS_GLASSES_STATUS -> Status(
                        GlassesStatus(
                            screenOn = r.readBool(),
                            activeApp = r.readU8(),
                            batLeft = r.readU8(),
                            batRight = r.readU8(),
                            worn = r.readBool(),
                            handoffActive = r.readBool(),
                            fpsX10 = r.readU16(),
                        ),
                    )
                    else -> throw ProtoException(ErrorKind.INVALID_TAG, "Unknown System tag=$tag")
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // CHANNEL_NOTIFY (0x15)
    // -------------------------------------------------------------------------

    enum class NotifyAppKind(val wireValue: Int) {
        GENERIC(0),
        WECHAT(1),
        LARK(2),
        SMS(3),
        CALENDAR(4),
        PHONE_CALL(5),
        NAVIGATION(6),
        MUSIC(7);

        companion object {
            fun fromWire(v: Int): NotifyAppKind =
                entries.firstOrNull { it.wireValue == v }
                    ?: throw ProtoException(ErrorKind.INVALID_TAG, "Unknown NotifyAppKind=$v")
        }
    }

    data class NotificationToast(
        val id: Long,
        val app: NotifyAppKind,
        val ttlMs: Int,
        val sender: String,
        val preview: String,
        val icon16x16: ByteArray? = null,
    ) {
        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is NotificationToast) return false
            val iconsMatch = when {
                icon16x16 == null && other.icon16x16 == null -> true
                icon16x16 != null && other.icon16x16 != null -> icon16x16.contentEquals(other.icon16x16)
                else -> false
            }
            return id == other.id &&
                app == other.app &&
                ttlMs == other.ttlMs &&
                sender == other.sender &&
                preview == other.preview &&
                iconsMatch
        }

        override fun hashCode(): Int {
            var result = id.hashCode()
            result = 31 * result + app.hashCode()
            result = 31 * result + ttlMs
            result = 31 * result + sender.hashCode()
            result = 31 * result + preview.hashCode()
            result = 31 * result + (icon16x16?.contentHashCode() ?: 0)
            return result
        }
    }

    data class NotificationDismiss(val id: Long)

    fun encodeNotify(msg: NotifyMessage): ByteArray = msg.encode()

    fun decodeNotify(buf: ByteArray): NotifyMessage = NotifyMessage.decode(buf)

    sealed class NotifyMessage {
        data class Toast(val toast: NotificationToast) : NotifyMessage()
        data class Dismiss(val dismiss: NotificationDismiss) : NotifyMessage()

        fun encode(): ByteArray {
            val w = WireWriter(160)
            w.writeU8(PROTOCOL_VERSION)
            when (this) {
                is Toast -> {
                    w.writeU8(TAG_NOTIFY_TOAST)
                    w.writeU32(toast.id)
                    w.writeU8(toast.app.wireValue)
                    w.writeU16(toast.ttlMs.coerceIn(0, 0xFFFF))
                    w.writeStr(toast.sender, MAX_NOTIFY_SENDER_BYTES)
                    w.writeStr(toast.preview, MAX_NOTIFY_PREVIEW_BYTES)
                    val icon = toast.icon16x16
                    if (icon != null && icon.size == NOTIFY_ICON_16X16_BYTES) {
                        w.writeU8(1)
                        w.writeRaw(icon)
                    }
                }
                is Dismiss -> {
                    w.writeU8(TAG_NOTIFY_DISMISS)
                    w.writeU32(dismiss.id)
                }
            }
            return w.toByteArray()
        }

        companion object {
            fun decode(buf: ByteArray): NotifyMessage {
                val r = WireReader(buf)
                val ver = r.readU8()
                if (ver != PROTOCOL_VERSION) {
                    throw ProtoException(ErrorKind.UNSUPPORTED_VERSION, "Notify version=$ver")
                }
                return when (val tag = r.readU8()) {
                    TAG_NOTIFY_TOAST -> {
                        val id = r.readU32()
                        val app = NotifyAppKind.fromWire(r.readU8())
                        val ttlMs = r.readU16()
                        val sender = r.readStr(MAX_NOTIFY_SENDER_BYTES)
                        val preview = r.readStr(MAX_NOTIFY_PREVIEW_BYTES)
                        val icon16x16 = if (r.isEmpty) {
                            null
                        } else {
                            when (val iconFlag = r.readU8()) {
                                0 -> null
                                1 -> r.readExact(NOTIFY_ICON_16X16_BYTES)
                                else -> throw ProtoException(
                                    ErrorKind.INVALID_TAG,
                                    "Invalid NotificationToast icon flag=$iconFlag",
                                )
                            }
                        }
                        Toast(
                            NotificationToast(
                                id = id,
                                app = app,
                                ttlMs = ttlMs,
                                sender = sender,
                                preview = preview,
                                icon16x16 = icon16x16,
                            ),
                        )
                    }
                    TAG_NOTIFY_DISMISS -> Dismiss(NotificationDismiss(id = r.readU32()))
                    else -> throw ProtoException(ErrorKind.INVALID_TAG, "Unknown Notify tag=$tag")
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // CHANNEL_APP (0xF1) -> Nav (0x01)
    // -------------------------------------------------------------------------

    enum class Maneuver(val wireValue: Int) {
        STRAIGHT(0),
        TURN_RIGHT(1),
        TURN_LEFT(2),
        SLIGHT_RIGHT(3),
        SLIGHT_LEFT(4),
        UTURN(5),
        ROUNDABOUT(6),
        ARRIVE(7);

        companion object {
            fun fromWire(v: Int): Maneuver =
                entries.firstOrNull { it.wireValue == v }
                    ?: throw ProtoException(ErrorKind.INVALID_TAG, "Unknown Maneuver=$v")
        }
    }

    enum class NavDisplayMode(val wireValue: Int) {
        IMMERSIVE_3D(0),
        LITE(1),
        MAP_2D(2);

        companion object {
            fun fromWire(v: Int): NavDisplayMode =
                entries.firstOrNull { it.wireValue == v }
                    ?: throw ProtoException(ErrorKind.INVALID_TAG, "Unknown NavDisplayMode=$v")
        }
    }

    data class NavSummary(
        val maneuver: Maneuver,
        val distToTurnM: Long,
        val remainingM: Long,
        val remainingMin: Int,
        val nearJunction: Boolean,
        val mode: NavDisplayMode,
        val roadName: String,
        val etaText: String,
    )

    data class RoutePoint(val xDm: Int, val zDm: Int)

    data class BuildingFootprint(
        val cxDm: Int,
        val czDm: Int,
        val wDm: Int,
        val dDm: Int,
        val hDm: Int,
        val yawCdeg: Int,
    )

    data class PoiLabel(
        val xDm: Int,
        val zDm: Int,
        val name: String,
    )

    data class NavVectorFrame(
        val seq: Int,
        val headingCdeg: Int,
        val speedCms: Int,
        val route: List<RoutePoint>,
        val buildings: List<BuildingFootprint>,
        val pois: List<PoiLabel>,
    )

    sealed class NavMessage {
        data class Summary(val summary: NavSummary) : NavMessage()
        data class VectorFrame(val frame: NavVectorFrame) : NavMessage()
        data object Stop : NavMessage()

        fun encode(): ByteArray {
            val w = WireWriter(256)
            w.writeU8(PROTOCOL_VERSION)
            w.writeU8(APP_TAG_NAV)
            encodeBody(w)
            return w.toByteArray()
        }

        internal fun encodeBody(w: WireWriter) {
            when (this) {
                is Summary -> {
                    w.writeU8(TAG_NAV_SUMMARY)
                    w.writeU8(summary.maneuver.wireValue)
                    w.writeU32(summary.distToTurnM)
                    w.writeU32(summary.remainingM)
                    w.writeU16(summary.remainingMin.coerceIn(0, 0xFFFF))
                    w.writeBool(summary.nearJunction)
                    w.writeU8(summary.mode.wireValue)
                    w.writeStr(summary.roadName, MAX_NAV_ROAD_BYTES)
                    w.writeStr(summary.etaText, MAX_NAV_ETA_BYTES)
                }
                is VectorFrame -> {
                    w.writeU8(TAG_NAV_VECTOR_FRAME)
                    w.writeU16(frame.seq)
                    w.writeI16(frame.headingCdeg)
                    w.writeU16(frame.speedCms)

                    val routeClipped = frame.route.take(MAX_ROUTE_POINTS)
                    w.writeU8(routeClipped.size)
                    for (pt in routeClipped) {
                        w.writeI16(pt.xDm)
                        w.writeI16(pt.zDm)
                    }

                    val buildingsClipped = frame.buildings.take(MAX_BUILDINGS)
                    w.writeU8(buildingsClipped.size)
                    for (b in buildingsClipped) {
                        w.writeI16(b.cxDm)
                        w.writeI16(b.czDm)
                        w.writeU16(b.wDm)
                        w.writeU16(b.dDm)
                        w.writeU16(b.hDm)
                        w.writeI16(b.yawCdeg)
                    }

                    val poisClipped = frame.pois.take(MAX_POIS)
                    w.writeU8(poisClipped.size)
                    for (p in poisClipped) {
                        w.writeI16(p.xDm)
                        w.writeI16(p.zDm)
                        w.writeStr(p.name, MAX_NAV_POI_NAME_BYTES)
                    }
                }
                Stop -> {
                    w.writeU8(TAG_NAV_STOP)
                }
            }
        }

        companion object {
            fun decode(buf: ByteArray): NavMessage {
                val r = WireReader(buf)
                val ver = r.readU8()
                if (ver != PROTOCOL_VERSION) {
                    throw ProtoException(ErrorKind.UNSUPPORTED_VERSION, "Nav version=$ver")
                }
                val appTag = r.readU8()
                if (appTag != APP_TAG_NAV) {
                    throw ProtoException(ErrorKind.INVALID_TAG, "Expected APP_TAG_NAV, got $appTag")
                }
                return decodeBody(r)
            }

            internal fun decodeBody(r: WireReader): NavMessage = when (val tag = r.readU8()) {
                TAG_NAV_SUMMARY -> Summary(
                    NavSummary(
                        maneuver = Maneuver.fromWire(r.readU8()),
                        distToTurnM = r.readU32(),
                        remainingM = r.readU32(),
                        remainingMin = r.readU16(),
                        nearJunction = r.readBool(),
                        mode = NavDisplayMode.fromWire(r.readU8()),
                        roadName = r.readStr(MAX_NAV_ROAD_BYTES),
                        etaText = r.readStr(MAX_NAV_ETA_BYTES),
                    ),
                )
                TAG_NAV_VECTOR_FRAME -> {
                    val seq = r.readU16()
                    val headingCdeg = r.readI16()
                    val speedCms = r.readU16()

                    val routeCount = r.readU8()
                    if (routeCount > MAX_ROUTE_POINTS) {
                        throw ProtoException(ErrorKind.BUFFER_TOO_SMALL, "routeCount=$routeCount > $MAX_ROUTE_POINTS")
                    }
                    val route = List(routeCount) { RoutePoint(xDm = r.readI16(), zDm = r.readI16()) }

                    val bCount = r.readU8()
                    if (bCount > MAX_BUILDINGS) {
                        throw ProtoException(ErrorKind.BUFFER_TOO_SMALL, "buildingCount=$bCount > $MAX_BUILDINGS")
                    }
                    val buildings = List(bCount) {
                        BuildingFootprint(
                            cxDm = r.readI16(),
                            czDm = r.readI16(),
                            wDm = r.readU16(),
                            dDm = r.readU16(),
                            hDm = r.readU16(),
                            yawCdeg = r.readI16(),
                        )
                    }

                    val pCount = r.readU8()
                    if (pCount > MAX_POIS) {
                        throw ProtoException(ErrorKind.BUFFER_TOO_SMALL, "poiCount=$pCount > $MAX_POIS")
                    }
                    val pois = List(pCount) {
                        PoiLabel(
                            xDm = r.readI16(),
                            zDm = r.readI16(),
                            name = r.readStr(MAX_NAV_POI_NAME_BYTES),
                        )
                    }

                    VectorFrame(NavVectorFrame(seq, headingCdeg, speedCms, route, buildings, pois))
                }
                TAG_NAV_STOP -> Stop
                else -> throw ProtoException(ErrorKind.INVALID_TAG, "Unknown Nav tag=$tag")
            }
        }
    }

    // -------------------------------------------------------------------------
    // CHANNEL_APP (0xF1) -> Music (0x02)
    // -------------------------------------------------------------------------

    data class MusicMeta(
        val playing: Boolean,
        val volumePct: Int,
        val durationMs: Long,
        val positionMs: Long,
        val title: String,
        val artist: String,
    )

    data class LyricSyllable(
        val charStart: Int,
        val charLen: Int,
        val offsetMs: Int,
        val durMs: Int,
    )

    data class MusicLyricLine(
        val lineIndex: Int,
        val startMs: Long,
        val durMs: Int,
        val text: String,
        val syllables: List<LyricSyllable> = emptyList(),
    )

    enum class MusicLayoutMode(val wireValue: Int, val label: String) {
        CENTERED(0, "居中三行"),
        LEFT_ALIGNED(1, "居左对齐"),
        MINIMAL_SINGLE_LINE(2, "极简单句");

        companion object {
            fun fromWire(v: Int): MusicLayoutMode =
                entries.firstOrNull { it.wireValue == v } ?: CENTERED

            internal fun fromWireStrict(v: Int): MusicLayoutMode =
                entries.firstOrNull { it.wireValue == v }
                    ?: throw ProtoException(ErrorKind.INVALID_TAG, "Unknown MusicLayoutMode=$v")
        }
    }

    data class MusicStyleConfig(
        val layoutMode: MusicLayoutMode = MusicLayoutMode.CENTERED,
        val boldFont: Boolean = false,
        val showControls: Boolean = true,
        val showHeader: Boolean = true,
    ) {
        fun toWireFlags(): Int =
            (if (boldFont) MUSIC_STYLE_FLAG_BOLD_FONT else 0) or
                (if (showControls) MUSIC_STYLE_FLAG_SHOW_CONTROLS else 0) or
                (if (showHeader) MUSIC_STYLE_FLAG_SHOW_HEADER else 0)

        companion object {
            fun fromWireParts(layoutMode: MusicLayoutMode, flags: Int): MusicStyleConfig =
                MusicStyleConfig(
                    layoutMode = layoutMode,
                    boldFont = (flags and MUSIC_STYLE_FLAG_BOLD_FONT) != 0,
                    showControls = (flags and MUSIC_STYLE_FLAG_SHOW_CONTROLS) != 0,
                    showHeader = (flags and MUSIC_STYLE_FLAG_SHOW_HEADER) != 0,
                )
        }
    }

    /**
     * Encodes [MusicStyleConfig] as exact 5-byte `CHANNEL_APP` (`0xF1`) payload:
     * `[0x01, 0x02, 0x05, layoutMode, flags]`.
     */
    fun encodeMusicStyleConfig(config: MusicStyleConfig): ByteArray =
        MusicMessage.StyleConfig(config).encode()

    /**
     * Safely decodes a `MusicStyleConfig` payload (`[0x01, 0x02, 0x05, layoutMode, flags]`),
     * or returns `null` if malformed or not a `StyleConfig` message.
     */
    fun decodeMusicStyleConfig(payload: ByteArray): MusicStyleConfig? {
        if (payload.size < 5) return null
        val decoded = runCatching { MusicMessage.decode(payload) }.getOrNull() ?: return null
        return (decoded as? MusicMessage.StyleConfig)?.config
    }

    sealed class MusicControl {
        data object TogglePlay : MusicControl()
        data object Next : MusicControl()
        data object Prev : MusicControl()
        data class VolumeDelta(val delta: Int) : MusicControl()
    }

    sealed class MusicMessage {
        data class Meta(val meta: MusicMeta) : MusicMessage()
        data class LyricLine(val line: MusicLyricLine) : MusicMessage()
        data object ClearLyrics : MusicMessage()
        data class Control(val control: MusicControl) : MusicMessage()
        data class StyleConfig(val config: MusicStyleConfig) : MusicMessage()

        fun encode(): ByteArray {
            val w = WireWriter(160)
            w.writeU8(PROTOCOL_VERSION)
            w.writeU8(APP_TAG_MUSIC)
            encodeBody(w)
            return w.toByteArray()
        }

        internal fun encodeBody(w: WireWriter) {
            when (this) {
                is Meta -> {
                    w.writeU8(TAG_MUSIC_META)
                    w.writeBool(meta.playing)
                    w.writeU8(meta.volumePct.coerceIn(0, 100))
                    w.writeU32(meta.durationMs)
                    w.writeU32(meta.positionMs)
                    w.writeStr(meta.title, MAX_MUSIC_TITLE_BYTES)
                    w.writeStr(meta.artist, MAX_MUSIC_ARTIST_BYTES)
                }
                is LyricLine -> {
                    w.writeU8(TAG_MUSIC_LYRIC_LINE)
                    w.writeU16(line.lineIndex)
                    w.writeU32(line.startMs)
                    w.writeU16(line.durMs.coerceIn(0, 0xFFFF))
                    w.writeStr(line.text, MAX_MUSIC_LYRIC_BYTES)
                    val syls = line.syllables.take(MAX_LYRIC_SYLLABLES)
                    w.writeU8(syls.size)
                    for (s in syls) {
                        w.writeU8(s.charStart)
                        w.writeU8(s.charLen)
                        w.writeU16(s.offsetMs)
                        w.writeU16(s.durMs)
                    }
                }
                ClearLyrics -> {
                    w.writeU8(TAG_MUSIC_CLEAR_LYRICS)
                }
                is Control -> {
                    w.writeU8(TAG_MUSIC_CONTROL)
                    when (control) {
                        MusicControl.TogglePlay -> w.writeU8(CTRL_MUSIC_TOGGLE_PLAY)
                        MusicControl.Next -> w.writeU8(CTRL_MUSIC_NEXT)
                        MusicControl.Prev -> w.writeU8(CTRL_MUSIC_PREV)
                        is MusicControl.VolumeDelta -> {
                            w.writeU8(CTRL_MUSIC_VOLUME_DELTA)
                            w.writeI8(control.delta.coerceIn(-128, 127))
                        }
                    }
                }
                is StyleConfig -> {
                    w.writeU8(TAG_MUSIC_STYLE_CONFIG)
                    w.writeU8(config.layoutMode.wireValue)
                    w.writeU8(config.toWireFlags())
                }
            }
        }

        companion object {
            fun decode(buf: ByteArray): MusicMessage {
                val r = WireReader(buf)
                val ver = r.readU8()
                if (ver != PROTOCOL_VERSION) {
                    throw ProtoException(ErrorKind.UNSUPPORTED_VERSION, "Music version=$ver")
                }
                val appTag = r.readU8()
                if (appTag != APP_TAG_MUSIC) {
                    throw ProtoException(ErrorKind.INVALID_TAG, "Expected APP_TAG_MUSIC, got $appTag")
                }
                return decodeBody(r)
            }

            internal fun decodeBody(r: WireReader): MusicMessage = when (val tag = r.readU8()) {
                TAG_MUSIC_META -> Meta(
                    MusicMeta(
                        playing = r.readBool(),
                        volumePct = r.readU8(),
                        durationMs = r.readU32(),
                        positionMs = r.readU32(),
                        title = r.readStr(MAX_MUSIC_TITLE_BYTES),
                        artist = r.readStr(MAX_MUSIC_ARTIST_BYTES),
                    ),
                )
                TAG_MUSIC_LYRIC_LINE -> {
                    val lineIndex = r.readU16()
                    val startMs = r.readU32()
                    val durMs = r.readU16()
                    val text = r.readStr(MAX_MUSIC_LYRIC_BYTES)
                    val sylCount = r.readU8()
                    if (sylCount > MAX_LYRIC_SYLLABLES) {
                        throw ProtoException(ErrorKind.BUFFER_TOO_SMALL, "sylCount=$sylCount > $MAX_LYRIC_SYLLABLES")
                    }
                    val syllables = List(sylCount) {
                        LyricSyllable(
                            charStart = r.readU8(),
                            charLen = r.readU8(),
                            offsetMs = r.readU16(),
                            durMs = r.readU16(),
                        )
                    }
                    LyricLine(MusicLyricLine(lineIndex, startMs, durMs, text, syllables))
                }
                TAG_MUSIC_CLEAR_LYRICS -> ClearLyrics
                TAG_MUSIC_CONTROL -> {
                    val ctrl = when (val ct = r.readU8()) {
                        CTRL_MUSIC_TOGGLE_PLAY -> MusicControl.TogglePlay
                        CTRL_MUSIC_NEXT -> MusicControl.Next
                        CTRL_MUSIC_PREV -> MusicControl.Prev
                        CTRL_MUSIC_VOLUME_DELTA -> MusicControl.VolumeDelta(r.readI8())
                        else -> throw ProtoException(ErrorKind.INVALID_TAG, "Unknown MusicControl tag=$ct")
                    }
                    Control(ctrl)
                }
                TAG_MUSIC_STYLE_CONFIG -> {
                    val layoutMode = MusicLayoutMode.fromWireStrict(r.readU8())
                    val flags = r.readU8()
                    StyleConfig(MusicStyleConfig.fromWireParts(layoutMode, flags))
                }
                else -> throw ProtoException(ErrorKind.INVALID_TAG, "Unknown Music tag=$tag")
            }
        }
    }

    // -------------------------------------------------------------------------
    // CHANNEL_APP (0xF1) -> Reader (0x03)
    // -------------------------------------------------------------------------

    data class BookMeta(
        val bookId: Long,
        val totalBytes: Long,
        val curOffset: Long,
        val title: String,
        val chapter: String,
    )

    data class BookTextChunk(
        val bookId: Long,
        val offset: Long,
        val text: String,
    )

    data class ReaderProgress(
        val bookId: Long,
        val offset: Long,
        val progressPermille: Int,
    )

    sealed class ReaderMessage {
        data class Meta(val meta: BookMeta) : ReaderMessage()
        data class Chunk(val chunk: BookTextChunk) : ReaderMessage()
        data class Progress(val progress: ReaderProgress) : ReaderMessage()
        data class RequestChunk(val bookId: Long, val offset: Long) : ReaderMessage()

        fun encode(): ByteArray {
            val w = WireWriter(384)
            w.writeU8(PROTOCOL_VERSION)
            w.writeU8(APP_TAG_READER)
            encodeBody(w)
            return w.toByteArray()
        }

        internal fun encodeBody(w: WireWriter) {
            when (this) {
                is Meta -> {
                    w.writeU8(TAG_READER_META)
                    w.writeU32(meta.bookId)
                    w.writeU32(meta.totalBytes)
                    w.writeU32(meta.curOffset)
                    w.writeStr(meta.title, MAX_READER_TITLE_BYTES)
                    w.writeStr(meta.chapter, MAX_READER_CHAPTER_BYTES)
                }
                is Chunk -> {
                    w.writeU8(TAG_READER_CHUNK)
                    w.writeU32(chunk.bookId)
                    w.writeU32(chunk.offset)
                    w.writeStr(chunk.text, MAX_READER_CHUNK_BYTES)
                }
                is Progress -> {
                    w.writeU8(TAG_READER_PROGRESS)
                    w.writeU32(progress.bookId)
                    w.writeU32(progress.offset)
                    w.writeU16(progress.progressPermille.coerceIn(0, 1000))
                }
                is RequestChunk -> {
                    w.writeU8(TAG_READER_REQUEST_CHUNK)
                    w.writeU32(bookId)
                    w.writeU32(offset)
                }
            }
        }

        companion object {
            fun decode(buf: ByteArray): ReaderMessage {
                val r = WireReader(buf)
                val ver = r.readU8()
                if (ver != PROTOCOL_VERSION) {
                    throw ProtoException(ErrorKind.UNSUPPORTED_VERSION, "Reader version=$ver")
                }
                val appTag = r.readU8()
                if (appTag != APP_TAG_READER) {
                    throw ProtoException(ErrorKind.INVALID_TAG, "Expected APP_TAG_READER, got $appTag")
                }
                return decodeBody(r)
            }

            internal fun decodeBody(r: WireReader): ReaderMessage = when (val tag = r.readU8()) {
                TAG_READER_META -> Meta(
                    BookMeta(
                        bookId = r.readU32(),
                        totalBytes = r.readU32(),
                        curOffset = r.readU32(),
                        title = r.readStr(MAX_READER_TITLE_BYTES),
                        chapter = r.readStr(MAX_READER_CHAPTER_BYTES),
                    ),
                )
                TAG_READER_CHUNK -> Chunk(
                    BookTextChunk(
                        bookId = r.readU32(),
                        offset = r.readU32(),
                        text = r.readStr(MAX_READER_CHUNK_BYTES),
                    ),
                )
                TAG_READER_PROGRESS -> Progress(
                    ReaderProgress(
                        bookId = r.readU32(),
                        offset = r.readU32(),
                        progressPermille = r.readU16(),
                    ),
                )
                TAG_READER_REQUEST_CHUNK -> RequestChunk(
                    bookId = r.readU32(),
                    offset = r.readU32(),
                )
                else -> throw ProtoException(ErrorKind.INVALID_TAG, "Unknown Reader tag=$tag")
            }
        }
    }

    // -------------------------------------------------------------------------
    // Unified CHANNEL_APP (0xF1) Dispatcher
    // -------------------------------------------------------------------------

    sealed class AppPayload {
        data class Nav(val message: NavMessage) : AppPayload()
        data class Music(val message: MusicMessage) : AppPayload()
        data class Reader(val message: ReaderMessage) : AppPayload()

        fun encode(): ByteArray = when (this) {
            is Nav -> message.encode()
            is Music -> message.encode()
            is Reader -> message.encode()
        }

        companion object {
            fun decode(buf: ByteArray): AppPayload {
                val r = WireReader(buf)
                val ver = r.readU8()
                if (ver != PROTOCOL_VERSION) {
                    throw ProtoException(ErrorKind.UNSUPPORTED_VERSION, "AppPayload version=$ver")
                }
                return when (val appTag = r.readU8()) {
                    APP_TAG_NAV -> Nav(NavMessage.decodeBody(r))
                    APP_TAG_MUSIC -> Music(MusicMessage.decodeBody(r))
                    APP_TAG_READER -> Reader(ReaderMessage.decodeBody(r))
                    else -> throw ProtoException(ErrorKind.INVALID_TAG, "Unknown AppPayload appTag=$appTag")
                }
            }
        }
    }
}
