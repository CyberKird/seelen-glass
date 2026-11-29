use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A rounded rectangle of a widget that should be drawn as liquid glass by the
/// native glass engine, behind the webview. Coordinates are CSS pixels relative
/// to the widget window; `dpr` converts them to physical pixels.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(all(feature = "gen-binds", not(feature = "salvo")), derive(ts_rs::TS))]
#[cfg_attr(all(feature = "gen-binds", not(feature = "salvo")), ts(export))]
#[serde(default, rename_all = "camelCase")]
pub struct GlassShape {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// corner radius in CSS pixels
    pub radius: f32,
    /// 0..1 opacity of the whole glass (follows the element opacity)
    pub opacity: f32,
    /// how strongly the rim bends what is behind, 0..1
    pub refraction: f32,
    /// width of the curved rim in CSS pixels
    pub bevel: f32,
    /// chromatic split at the rim, 0..1
    pub dispersion: f32,
    /// how much of the blurred backdrop is mixed in, 0..1
    pub frost: f32,
    /// tint as straight rgba, each 0..1
    pub tint: [f32; 4],
    /// strength of the specular rim light, 0..1
    pub light: f32,
    /// angle of the light in degrees, 0 = from the top
    pub light_angle: f32,
}

/// Everything a widget window wants drawn as glass, sent whenever it changes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(all(feature = "gen-binds", not(feature = "salvo")), derive(ts_rs::TS))]
#[cfg_attr(all(feature = "gen-binds", not(feature = "salvo")), ts(export))]
#[serde(default, rename_all = "camelCase")]
pub struct GlassLayer {
    /// device pixel ratio of the webview when the shapes were measured
    pub dpr: f32,
    pub shapes: Vec<GlassShape>,
    /// A running slide of the shapes (e.g. dock auto-hide). When present, the
    /// shapes are reported without the translation and the engine animates it
    /// itself, in step with the display, instead of chasing frame reports.
    pub motion: Option<GlassMotion>,
}

/// A CSS transform transition, replayed natively by the glass engine.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(all(feature = "gen-binds", not(feature = "salvo")), derive(ts_rs::TS))]
#[cfg_attr(all(feature = "gen-binds", not(feature = "salvo")), ts(export))]
#[serde(default, rename_all = "camelCase")]
pub struct GlassMotion {
    /// translation in CSS px at the start of the transition
    pub from: [f32; 2],
    /// translation in CSS px at the end of the transition
    pub to: [f32; 2],
    pub duration_ms: f32,
    /// progress (0..1, before easing) when the layer was sent
    pub progress: f32,
    /// cubic-bezier control points x1, y1, x2, y2
    pub easing: [f32; 4],
}
