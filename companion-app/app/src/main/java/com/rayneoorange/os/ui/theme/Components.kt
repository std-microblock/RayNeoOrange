package com.rayneoorange.os.ui.theme

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.rayneoorange.os.notify.NotificationBridge

/**
 * Single-layer matte charcoal surface block (`#141416`, borderless against pure OLED `#000000`).
 * NEVER nest another [SurfaceBlock] inside this container — use spacing, [HairlineDivider],
 * or borderless `#1E1E22` tonal controls inside.
 */
@Composable
fun SurfaceBlock(
    modifier: Modifier = Modifier,
    cornerRadius: Dp = 22.dp,
    borderColor: Color? = null,
    containerColor: Color = OrangeColors.SurfaceCard,
    contentPadding: PaddingValues = PaddingValues(0.dp),
    onClick: (() -> Unit)? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    val shape = RoundedCornerShape(cornerRadius)
    Surface(
        modifier = modifier
            .then(
                if (onClick != null) {
                    Modifier
                        .clip(shape)
                        .clickable(onClick = onClick)
                } else {
                    Modifier
                },
            ),
        shape = shape,
        color = containerColor,
        border = borderColor?.let { BorderStroke(0.5.dp, it) },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(contentPadding),
            content = content,
        )
    }
}

/**
 * Uniform monochrome circular icon well (`#232327` circle + crisp `#F2F5F4` white vector icon).
 * When [active] is true, gently transitions into the restrained Deep Optical Emerald well (`#144A3C`).
 */
@Composable
fun MonoIconCircle(
    icon: ImageVector,
    modifier: Modifier = Modifier,
    size: Dp = 38.dp,
    iconSize: Dp = 19.dp,
    active: Boolean = false,
    iconTint: Color = if (active) OrangeColors.EmeraldInk else OrangeColors.IconMono,
    backgroundColor: Color = if (active) OrangeColors.EmeraldFill else OrangeColors.IconWell,
) {
    val animBg by animateColorAsState(
        targetValue = backgroundColor,
        animationSpec = tween(180),
        label = "monoWellBg",
    )
    val animTint by animateColorAsState(
        targetValue = iconTint,
        animationSpec = tween(180),
        label = "monoWellTint",
    )

    Box(
        modifier = modifier
            .size(size)
            .clip(CircleShape)
            .background(animBg),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            imageVector = icon,
            contentDescription = null,
            tint = animTint,
            modifier = Modifier.size(iconSize),
        )
    }
}

@Composable
fun HairlineDivider(
    modifier: Modifier = Modifier,
    insetStart: Dp = 0.dp,
    insetEnd: Dp = 0.dp,
) {
    HorizontalDivider(
        modifier = modifier.padding(start = insetStart, end = insetEnd),
        thickness = 0.5.dp,
        color = OrangeColors.Hairline,
    )
}

/**
 * Clean light-weight top screen header matching Official RayNeo `探索` typography.
 */
@Composable
fun EditorialHeader(
    title: String,
    modifier: Modifier = Modifier,
    subtitle: String? = null,
    trailing: (@Composable () -> Unit)? = null,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .padding(top = 14.dp, bottom = 14.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Text(
                text = title,
                style = MaterialTheme.typography.headlineMedium,
                color = OrangeColors.InkPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (!subtitle.isNullOrBlank()) {
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (trailing != null) {
            trailing()
        }
    }
}

@Composable
fun SectionKicker(
    title: String,
    modifier: Modifier = Modifier,
    actionLabel: String? = null,
    actionColor: Color = OrangeColors.Emerald,
    onAction: (() -> Unit)? = null,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .padding(top = 18.dp, bottom = 10.dp, start = 4.dp, end = 4.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = title,
            style = MaterialTheme.typography.bodySmall.copy(
                fontSize = 13.sp,
                fontWeight = FontWeight.Normal,
            ),
            color = OrangeColors.InkSecondary,
        )
        if (!actionLabel.isNullOrBlank() && onAction != null) {
            Text(
                text = actionLabel,
                style = MaterialTheme.typography.labelMedium,
                color = actionColor,
                modifier = Modifier
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onAction)
                    .padding(horizontal = 6.dp, vertical = 2.dp),
            )
        }
    }
}

@Composable
fun StatusBadgePill(
    label: String,
    modifier: Modifier = Modifier,
    active: Boolean = false,
    tint: Color = if (active) OrangeColors.Emerald else OrangeColors.InkSecondary,
    backgroundColor: Color = if (active) OrangeColors.EmeraldTint else OrangeColors.SurfaceRaised,
    pulsingDot: Boolean = false,
) {
    Row(
        modifier = modifier
            .clip(RoundedCornerShape(999.dp))
            .background(backgroundColor)
            .padding(horizontal = 10.dp, vertical = 5.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        if (pulsingDot) {
            LiveDot(color = tint, pulsing = true, size = 5.dp)
        }
        Text(
            text = label,
            style = MaterialTheme.typography.labelSmall.copy(
                fontWeight = FontWeight.Medium,
                fontFeatureSettings = "tnum",
            ),
            color = tint,
            maxLines = 1,
            softWrap = false,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/**
 * Restrained monochrome switch with Deep Optical Emerald active track.
 */
@Composable
fun MinimalSwitch(
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    val trackColor by animateColorAsState(
        targetValue = when {
            !enabled -> Color(0xFF1A1A1E)
            checked -> OrangeColors.EmeraldFillLifted
            else -> Color(0xFF28282E)
        },
        animationSpec = tween(180),
        label = "switchTrack",
    )
    val thumbColor by animateColorAsState(
        targetValue = when {
            !enabled -> OrangeColors.InkTertiary
            checked -> OrangeColors.EmeraldInk
            else -> Color(0xFF9EA2A8)
        },
        animationSpec = tween(180),
        label = "switchThumb",
    )
    val thumbOffset by animateDpAsState(
        targetValue = if (checked) 21.dp else 3.dp,
        animationSpec = tween(180, easing = FastOutSlowInEasing),
        label = "switchOffset",
    )

    Box(
        modifier = modifier
            .size(width = 46.dp, height = 32.dp)
            .toggleable(
                value = checked,
                enabled = enabled,
                role = Role.Switch,
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onValueChange = onCheckedChange,
            ),
        contentAlignment = Alignment.CenterStart,
    ) {
        Box(
            modifier = Modifier
                .size(width = 44.dp, height = 26.dp)
                .clip(CircleShape)
                .background(trackColor),
            contentAlignment = Alignment.CenterStart,
        ) {
            Box(
                modifier = Modifier
                    .offset(x = thumbOffset)
                    .size(20.dp)
                    .clip(CircleShape)
                    .background(thumbColor),
            )
        }
    }
}

/**
 * Official RayNeo Explore-style clean monochrome list row:
 * bare crisp white leading icon (`#F2F5F4`), clean title, optional quiet subtitle/value,
 * and muted trailing chevron or custom trailing composable.
 */
@Composable
fun MonoListRow(
    icon: ImageVector,
    title: String,
    modifier: Modifier = Modifier,
    subtitle: String? = null,
    value: String? = null,
    valueColor: Color = OrangeColors.InkSecondary,
    showChevron: Boolean = true,
    trailing: (@Composable () -> Unit)? = null,
    onClick: (() -> Unit)? = null,
) {
    val rowMod = if (onClick != null) {
        modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 18.dp, vertical = 17.dp)
    } else {
        modifier
            .fillMaxWidth()
            .padding(horizontal = 18.dp, vertical = 17.dp)
    }

    Row(
        modifier = rowMod,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(
            imageVector = icon,
            contentDescription = null,
            tint = OrangeColors.IconMono,
            modifier = Modifier.size(22.dp),
        )
        Column(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = title,
                style = MaterialTheme.typography.bodyLarge.copy(fontSize = 15.5.sp),
                color = OrangeColors.InkPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (!subtitle.isNullOrBlank()) {
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (trailing != null) {
            trailing()
        } else {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                if (!value.isNullOrBlank()) {
                    Text(
                        text = value,
                        style = MaterialTheme.typography.bodySmall.copy(
                            fontSize = 13.sp,
                            fontFeatureSettings = "tnum",
                        ),
                        color = valueColor,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                if (showChevron) {
                    Icon(
                        imageVector = Icons.Rounded.ChevronRight,
                        contentDescription = null,
                        tint = OrangeColors.InkTertiary,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
        }
    }
}

@Composable
fun SettingToggleRow(
    title: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    subtitle: String? = null,
    enabled: Boolean = true,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .clickable(enabled = enabled) { onCheckedChange(!checked) }
            .padding(vertical = 14.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(
            modifier = Modifier
                .weight(1f)
                .padding(end = 16.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = title,
                style = MaterialTheme.typography.bodyLarge,
                color = if (enabled) OrangeColors.InkPrimary else OrangeColors.InkTertiary,
            )
            if (!subtitle.isNullOrBlank()) {
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = OrangeColors.InkSecondary,
                )
            }
        }
        MinimalSwitch(
            checked = checked,
            onCheckedChange = onCheckedChange,
            enabled = enabled,
        )
    }
}

/**
 * Borderless monochrome segmented pill tray (`#1E1E22`) with Deep Optical Emerald (`#144A3C`) active fill.
 */
@Composable
fun <T> SegmentedPillControl(
    options: List<Pair<T, String>>,
    selected: T,
    onSelect: (T) -> Unit,
    modifier: Modifier = Modifier,
    compact: Boolean = false,
) {
    val outerRadius = if (compact) 11.dp else 13.dp
    val innerRadius = if (compact) 8.dp else 10.dp
    val vPad = if (compact) 7.dp else 10.dp
    val hPad = if (compact) 6.dp else 10.dp

    Row(
        modifier = modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(outerRadius))
            .background(OrangeColors.SurfaceRaised)
            .padding(3.dp),
        horizontalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        for ((optionValue, label) in options) {
            val isSelected = optionValue == selected
            val bgColor by animateColorAsState(
                targetValue = if (isSelected) OrangeColors.EmeraldFill else Color.Transparent,
                animationSpec = tween(160),
                label = "segBg",
            )
            val txtColor by animateColorAsState(
                targetValue = if (isSelected) OrangeColors.EmeraldInk else OrangeColors.InkSecondary,
                animationSpec = tween(160),
                label = "segTxt",
            )
            Box(
                modifier = Modifier
                    .weight(1f)
                    .clip(RoundedCornerShape(innerRadius))
                    .background(bgColor)
                    .clickable { onSelect(optionValue) }
                    .padding(vertical = vPad, horizontal = hPad),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = label,
                    style = if (compact) {
                        MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum")
                    } else {
                        MaterialTheme.typography.labelMedium
                    },
                    fontWeight = if (isSelected) FontWeight.Medium else FontWeight.Normal,
                    color = txtColor,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun WaveguideSlider(
    value: Float,
    onValueChange: (Float) -> Unit,
    onValueChangeFinished: () -> Unit,
    valueRange: ClosedFloatingPointRange<Float>,
    modifier: Modifier = Modifier,
    compact: Boolean = false,
) {
    val fraction = ((value - valueRange.start) / (valueRange.endInclusive - valueRange.start))
        .coerceIn(0f, 1f)
    val thumbSize = if (compact) 16.dp else 19.dp
    val trackHeightDp = 4.dp

    Slider(
        value = value,
        onValueChange = onValueChange,
        onValueChangeFinished = onValueChangeFinished,
        valueRange = valueRange,
        modifier = modifier
            .fillMaxWidth()
            .then(if (compact) Modifier.height(28.dp) else Modifier),
        thumb = {
            Box(
                modifier = Modifier
                    .size(thumbSize)
                    .clip(CircleShape)
                    .background(OrangeColors.IconMono),
                contentAlignment = Alignment.Center,
            ) {
                Box(
                    modifier = Modifier
                        .size(6.dp)
                        .clip(CircleShape)
                        .background(OrangeColors.EmeraldFill),
                )
            }
        },
        track = {
            Canvas(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(thumbSize),
            ) {
                val trackHeight = trackHeightDp.toPx()
                val cy = size.height / 2f
                val radius = CornerRadius(trackHeight / 2f, trackHeight / 2f)
                drawRoundRect(
                    color = OrangeColors.SurfaceRaisedActive,
                    topLeft = Offset(0f, cy - trackHeight / 2f),
                    size = Size(size.width, trackHeight),
                    cornerRadius = radius,
                )
                val activeW = (size.width * fraction).coerceAtLeast(0f)
                if (activeW > 0f) {
                    drawRoundRect(
                        color = OrangeColors.EmeraldFillLifted,
                        topLeft = Offset(0f, cy - trackHeight / 2f),
                        size = Size(activeW, trackHeight),
                        cornerRadius = radius,
                    )
                }
            }
        },
    )
}

/**
 * Restrained Deep Optical Emerald primary pill button (`#144A3C` fill + `#E8F6F0` crisp ink).
 */
@Composable
fun PrimaryPillButton(
    label: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    icon: ImageVector? = null,
    enabled: Boolean = true,
    containerColor: Color = OrangeColors.EmeraldFill,
    contentColor: Color = OrangeColors.EmeraldInk,
) {
    val bg = if (enabled) containerColor else OrangeColors.SurfaceRaised
    val fg = if (enabled) contentColor else OrangeColors.InkTertiary

    Row(
        modifier = modifier
            .clip(RoundedCornerShape(16.dp))
            .background(bg)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 18.dp, vertical = 12.dp),
        horizontalArrangement = Arrangement.Center,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (icon != null) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = fg,
                modifier = Modifier
                    .padding(end = 6.dp)
                    .size(17.dp),
            )
        }
        Text(
            text = label,
            style = MaterialTheme.typography.labelLarge,
            color = fg,
            maxLines = 1,
            softWrap = false,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/**
 * Borderless tonal pill chip (`#1E1E22` neutral, `#144A3C` active emerald, muted crimson destructive).
 */
@Composable
fun TonalChip(
    label: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    icon: ImageVector? = null,
    active: Boolean = false,
    destructive: Boolean = false,
    enabled: Boolean = true,
) {
    val bgColor = when {
        !enabled -> OrangeColors.SurfaceRaised.copy(alpha = 0.5f)
        destructive -> OrangeColors.CrimsonSoft
        active -> OrangeColors.EmeraldFill
        else -> OrangeColors.SurfaceRaised
    }
    val textColor = when {
        !enabled -> OrangeColors.InkTertiary
        destructive -> OrangeColors.Crimson
        active -> OrangeColors.EmeraldInk
        else -> OrangeColors.InkPrimary
    }

    Row(
        modifier = modifier
            .clip(RoundedCornerShape(999.dp))
            .background(bgColor)
            .clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 14.dp, vertical = 8.dp),
        horizontalArrangement = Arrangement.Center,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (icon != null) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = textColor,
                modifier = Modifier
                    .padding(end = 5.dp)
                    .size(15.dp),
            )
        }
        Text(
            text = label,
            style = MaterialTheme.typography.labelMedium,
            fontWeight = FontWeight.Medium,
            color = textColor,
            maxLines = 1,
            softWrap = false,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
fun LiveDot(
    color: Color = OrangeColors.Emerald,
    modifier: Modifier = Modifier,
    pulsing: Boolean = false,
    size: Dp = 6.dp,
) {
    val haloAlpha = if (pulsing) {
        val transition = rememberInfiniteTransition(label = "liveDotPulse")
        val anim by transition.animateFloat(
            initialValue = 0.12f,
            targetValue = 0.42f,
            animationSpec = infiniteRepeatable(
                animation = tween(1200, easing = FastOutSlowInEasing),
                repeatMode = RepeatMode.Reverse,
            ),
            label = "haloAlpha",
        )
        anim
    } else {
        0f
    }

    Box(
        modifier = modifier.size(size * 2.0f),
        contentAlignment = Alignment.Center,
    ) {
        if (pulsing) {
            Box(
                modifier = Modifier
                    .size(size * 2.0f)
                    .clip(CircleShape)
                    .background(color.copy(alpha = haloAlpha)),
            )
        }
        Box(
            modifier = Modifier
                .size(size)
                .clip(CircleShape)
                .background(color),
        )
    }
}

/**
 * Lifecycle-aware state observing whether system Notification Listener access is granted,
 * automatically refreshing whenever the user returns from Android Settings.
 */
@Composable
fun rememberNotificationAccessGranted(): State<Boolean> {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val listenerConnected by NotificationBridge.listenerConnected.collectAsState()
    val state = remember(context) {
        mutableStateOf(NotificationBridge.isListenerEnabled(context))
    }

    DisposableEffect(lifecycleOwner, context) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                state.value = NotificationBridge.isListenerEnabled(context)
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    val combined = remember { mutableStateOf(false) }
    combined.value = state.value || listenerConnected
    return combined
}
