package com.rayneoorange.os.ui

import androidx.compose.runtime.Composable
import com.rayneoorange.os.OrangeApplication

/**
 * Deprecated placeholder: the standalone "应用" tab has been merged directly into
 * [GlassesTab]'s 2-column RayNeo Bento App Grid with dedicated per-app detail screens
 * in `AppDetailScreens.kt` ([NavDetailScreen], [MusicDetailScreen], [ReaderDetailScreen],
 * [NotificationsDetailScreen], [HandoffDetailScreen]).
 */
@Deprecated(
    message = "Merged into GlassesTab Bento App Grid and AppDetailScreens.kt",
)
@Composable
fun HubTab(
    @Suppress("UNUSED_PARAMETER") app: OrangeApplication,
    @Suppress("UNUSED_PARAMETER") onImportTxtBook: () -> Unit = {},
) = Unit
