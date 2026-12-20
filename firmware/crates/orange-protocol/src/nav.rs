//! Navigation sub-app (`CHANNEL_APP = 0xF1`, `APP_TAG_NAV = 0x01`) binary messages.
//!
//! Wire envelope on RNLink `Business::NativeAppData (0xF1)`:
//! ```text
//! [version: u8 = 0x01][app_tag: u8 = 0x01][msg_tag: u8][payload...]
//! ```
//!
//! Message tags:
//! - `0x01`: [`NavSummary`] (max 100 bytes)
//! - `0x02`: [`NavVectorFrame`] (up to 24 route pts + 20 buildings + 4 POIs, max 468 bytes <= 480 B)
//! - `0x03`: `NavMessage::Stop` (3 bytes)

use heapless::{String, Vec};

use crate::PROTOCOL_VERSION;
use crate::wire::{ProtoError, Reader, Writer};

/// Sub-app identifier on [`crate::CHANNEL_APP`] (`0xF1`) for Navigation.
pub const APP_TAG_NAV: u8 = 0x01;

/// `NavMessage` wire tags.
pub const TAG_SUMMARY: u8 = 0x01;
pub const TAG_VECTOR_FRAME: u8 = 0x02;
pub const TAG_STOP: u8 = 0x03;

/// Maximum route polyline vertices per [`NavVectorFrame`].
pub const MAX_ROUTE_POINTS: usize = 24;
/// Maximum extruded 2.5D building footprints per [`NavVectorFrame`].
pub const MAX_BUILDINGS: usize = 20;
/// Maximum floating POI labels per [`NavVectorFrame`].
pub const MAX_POIS: usize = 4;

/// Turn-by-turn navigation maneuver icon kind.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Maneuver {
    Straight = 0,
    TurnRight = 1,
    TurnLeft = 2,
    SlightRight = 3,
    SlightLeft = 4,
    Uturn = 5,
    Roundabout = 6,
    Arrive = 7,
}

impl Maneuver {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0 => Ok(Self::Straight),
            1 => Ok(Self::TurnRight),
            2 => Ok(Self::TurnLeft),
            3 => Ok(Self::SlightRight),
            4 => Ok(Self::SlightLeft),
            5 => Ok(Self::Uturn),
            6 => Ok(Self::Roundabout),
            7 => Ok(Self::Arrive),
            _ => Err(ProtoError::InvalidTag),
        }
    }
}

/// Visual rendering mode for glasses navigation HUD.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDisplayMode {
    Immersive3D = 0,
    Lite = 1,
    Map2D = 2,
}

impl NavDisplayMode {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0 => Ok(Self::Immersive3D),
            1 => Ok(Self::Lite),
            2 => Ok(Self::Map2D),
            _ => Err(ProtoError::InvalidTag),
        }
    }
}

/// Turn-by-turn navigation banner / summary (`msg_tag = 0x01`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavSummary {
    pub maneuver: Maneuver,
    pub dist_to_turn_m: u32,
    pub remaining_m: u32,
    pub remaining_min: u16,
    pub near_junction: bool,
    pub mode: NavDisplayMode,
    pub road_name: String<48>,
    pub eta_text: String<32>,
}

/// Ego-relative route polyline vertex in decimeters (`x` right, `z` forward).
///
/// Wire size: 4 bytes (`x_dm: i16 LE, z_dm: i16 LE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoutePoint {
    pub x_dm: i16,
    pub z_dm: i16,
}

/// Ego-relative 2.5D extruded building box in decimeters and centidegrees.
///
/// Wire size: 12 bytes (`cx_dm, cz_dm, w_dm, d_dm, h_dm, yaw_cdeg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildingFootprint {
    pub cx_dm: i16,
    pub cz_dm: i16,
    pub w_dm: u16,
    pub d_dm: u16,
    pub h_dm: u16,
    pub yaw_cdeg: i16,
}

/// Ego-relative floating POI marker in decimeters (`x` right, `z` forward).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoiLabel {
    pub x_dm: i16,
    pub z_dm: i16,
    pub name: String<24>,
}

/// Real-time local vector map snapshot for 2.5D GPU rendering (`msg_tag = 0x02`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavVectorFrame {
    pub seq: u16,
    pub heading_cdeg: i16,
    pub speed_cms: u16,
    pub route: Vec<RoutePoint, MAX_ROUTE_POINTS>,
    pub buildings: Vec<BuildingFootprint, MAX_BUILDINGS>,
    pub pois: Vec<PoiLabel, MAX_POIS>,
}

/// Navigation message enum (`CHANNEL_APP = 0xF1`, `APP_TAG_NAV = 0x01`).
#[allow(clippy::large_enum_variant)] // `no_std` crate without `alloc`; inline fixed-capacity buffers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavMessage {
    Summary(NavSummary),
    VectorFrame(NavVectorFrame),
    Stop,
}

impl NavMessage {
    /// Encode this message with its full `0xF1` header `[PROTOCOL_VERSION, APP_TAG_NAV, msg_tag, ...]`.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        let mut w = Writer::new(out);
        w.write_u8(PROTOCOL_VERSION)?;
        w.write_u8(APP_TAG_NAV)?;
        self.encode_body(&mut w)?;
        Ok(w.pos())
    }

    /// Decode a [`NavMessage`] from a full `0xF1` payload slice.
    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        let mut r = Reader::new(buf);
        let ver = r.read_u8()?;
        if ver != PROTOCOL_VERSION {
            return Err(ProtoError::UnsupportedVersion);
        }
        let app_tag = r.read_u8()?;
        if app_tag != APP_TAG_NAV {
            return Err(ProtoError::InvalidTag);
        }
        Self::decode_body(&mut r)
    }

    /// Encode only `[msg_tag, payload...]` (used by [`crate::AppPayload`]).
    pub fn encode_body(&self, w: &mut Writer<'_>) -> Result<(), ProtoError> {
        match self {
            Self::Summary(m) => {
                w.write_u8(TAG_SUMMARY)?;
                w.write_u8(m.maneuver.to_u8())?;
                w.write_u32(m.dist_to_turn_m)?;
                w.write_u32(m.remaining_m)?;
                w.write_u16(m.remaining_min)?;
                w.write_bool(m.near_junction)?;
                w.write_u8(m.mode.to_u8())?;
                w.write_str(&m.road_name)?;
                w.write_str(&m.eta_text)?;
            }
            Self::VectorFrame(f) => {
                w.write_u8(TAG_VECTOR_FRAME)?;
                w.write_u16(f.seq)?;
                w.write_i16(f.heading_cdeg)?;
                w.write_u16(f.speed_cms)?;

                w.write_u8(f.route.len() as u8)?;
                for pt in &f.route {
                    w.write_i16(pt.x_dm)?;
                    w.write_i16(pt.z_dm)?;
                }

                w.write_u8(f.buildings.len() as u8)?;
                for b in &f.buildings {
                    w.write_i16(b.cx_dm)?;
                    w.write_i16(b.cz_dm)?;
                    w.write_u16(b.w_dm)?;
                    w.write_u16(b.d_dm)?;
                    w.write_u16(b.h_dm)?;
                    w.write_i16(b.yaw_cdeg)?;
                }

                w.write_u8(f.pois.len() as u8)?;
                for p in &f.pois {
                    w.write_i16(p.x_dm)?;
                    w.write_i16(p.z_dm)?;
                    w.write_str(&p.name)?;
                }
            }
            Self::Stop => {
                w.write_u8(TAG_STOP)?;
            }
        }
        Ok(())
    }

    /// Decode `[msg_tag, payload...]` after `[version, app_tag]` have been consumed.
    pub fn decode_body(r: &mut Reader<'_>) -> Result<Self, ProtoError> {
        let tag = r.read_u8()?;
        match tag {
            TAG_SUMMARY => Ok(Self::Summary(NavSummary {
                maneuver: Maneuver::from_u8(r.read_u8()?)?,
                dist_to_turn_m: r.read_u32()?,
                remaining_m: r.read_u32()?,
                remaining_min: r.read_u16()?,
                near_junction: r.read_bool()?,
                mode: NavDisplayMode::from_u8(r.read_u8()?)?,
                road_name: r.read_str()?,
                eta_text: r.read_str()?,
            })),
            TAG_VECTOR_FRAME => {
                let seq = r.read_u16()?;
                let heading_cdeg = r.read_i16()?;
                let speed_cms = r.read_u16()?;

                let route_count = r.read_u8()? as usize;
                if route_count > MAX_ROUTE_POINTS {
                    return Err(ProtoError::BufferTooSmall);
                }
                let mut route = Vec::new();
                for _ in 0..route_count {
                    let pt = RoutePoint {
                        x_dm: r.read_i16()?,
                        z_dm: r.read_i16()?,
                    };
                    route.push(pt).map_err(|_| ProtoError::BufferTooSmall)?;
                }

                let building_count = r.read_u8()? as usize;
                if building_count > MAX_BUILDINGS {
                    return Err(ProtoError::BufferTooSmall);
                }
                let mut buildings = Vec::new();
                for _ in 0..building_count {
                    let b = BuildingFootprint {
                        cx_dm: r.read_i16()?,
                        cz_dm: r.read_i16()?,
                        w_dm: r.read_u16()?,
                        d_dm: r.read_u16()?,
                        h_dm: r.read_u16()?,
                        yaw_cdeg: r.read_i16()?,
                    };
                    buildings.push(b).map_err(|_| ProtoError::BufferTooSmall)?;
                }

                let poi_count = r.read_u8()? as usize;
                if poi_count > MAX_POIS {
                    return Err(ProtoError::BufferTooSmall);
                }
                let mut pois = Vec::new();
                for _ in 0..poi_count {
                    let p = PoiLabel {
                        x_dm: r.read_i16()?,
                        z_dm: r.read_i16()?,
                        name: r.read_str()?,
                    };
                    pois.push(p).map_err(|_| ProtoError::BufferTooSmall)?;
                }

                Ok(Self::VectorFrame(NavVectorFrame {
                    seq,
                    heading_cdeg,
                    speed_cms,
                    route,
                    buildings,
                    pois,
                }))
            }
            TAG_STOP => Ok(Self::Stop),
            _ => Err(ProtoError::InvalidTag),
        }
    }
}
