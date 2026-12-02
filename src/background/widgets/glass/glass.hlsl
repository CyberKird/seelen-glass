// Liquid glass for Seelen UI widgets.
//
// The backdrop (what is behind the widget, without any Seelen window in it)
// arrives as a texture. Every shape is a rounded rectangle seen as a slab of
// glass: a flat, clear top surrounded by a convex squircle bezel that bends
// what is behind it (Snell refraction), a crisp specular rim, a soft contact
// shadow, and a density that adapts to the backdrop so the content drawn on
// top (text, icons) stays readable over dark and bright scenes alike.

#define MAX_SHAPES 8
// 0 = real backdrop. 1 = synthetic test backdrop (bright | colour | dark) for
// the dock and toolbar windows, used only while tuning the look.
#define DEBUG_BG 0

cbuffer Frame : register(b0)
{
    float2 windowOrigin;   // screen px of the surface top-left
    float2 regionOrigin;   // screen px of the backdrop texture top-left
    float2 regionSize;     // backdrop texture size in px
    float shapeCount;
    float time;
    float2 surfaceOffset;  // where the render target's top-left is in the surface (px)
    float2 framePad;
    float4 rects[MAX_SHAPES];   // x, y, w, h in surface px
    float4 geo[MAX_SHAPES];     // radius, bevel, refraction, dispersion
    float4 look[MAX_SHAPES];    // frost, light, light angle (rad), opacity
    float4 tints[MAX_SHAPES];   // straight rgba
    // fusion with the glass of another widget: smooth union radius px (0 = alone),
    // clip line y in surface px, side kept (1 below, -1 above, 0 none), 1 = ghost
    float4 fuse[MAX_SHAPES];
};

Texture2D sharpTex : register(t0);
Texture2D frostTex : register(t1);
SamplerState linearClamp : register(s0);

struct VSOut
{
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
};

VSOut vs_main(uint id : SV_VertexID)
{
    VSOut o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.uv = uv;
    o.pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return o;
}

// ---------------------------------------------------------------- frost pass
// Dual Kawase filter: cheap, wide and stable blur built from a few passes at
// decreasing resolution. `texel` is the size of one source texel in uv.

cbuffer Blur : register(b1)
{
    float2 texel;
    float2 pad;
};

float4 ps_down(VSOut i) : SV_Target
{
    float2 h = texel * 0.5;
    float4 c = sharpTex.Sample(linearClamp, i.uv) * 4.0;
    c += sharpTex.Sample(linearClamp, i.uv - h);
    c += sharpTex.Sample(linearClamp, i.uv + h);
    c += sharpTex.Sample(linearClamp, i.uv + float2(h.x, -h.y));
    c += sharpTex.Sample(linearClamp, i.uv - float2(h.x, -h.y));
    return c / 8.0;
}

float4 ps_up(VSOut i) : SV_Target
{
    float2 h = texel * 0.5;
    float4 c = sharpTex.Sample(linearClamp, i.uv + float2(-h.x * 2.0, 0.0));
    c += sharpTex.Sample(linearClamp, i.uv + float2(-h.x, h.y)) * 2.0;
    c += sharpTex.Sample(linearClamp, i.uv + float2(0.0, h.y * 2.0));
    c += sharpTex.Sample(linearClamp, i.uv + float2(h.x, h.y)) * 2.0;
    c += sharpTex.Sample(linearClamp, i.uv + float2(h.x * 2.0, 0.0));
    c += sharpTex.Sample(linearClamp, i.uv + float2(h.x, -h.y)) * 2.0;
    c += sharpTex.Sample(linearClamp, i.uv + float2(0.0, -h.y * 2.0));
    c += sharpTex.Sample(linearClamp, i.uv + float2(-h.x, -h.y)) * 2.0;
    return c / 12.0;
}

// ---------------------------------------------------------------- glass pass
//
// The bezel is a convex squircle: height(x) = (1 - (1 - x)^4)^(1/4), x = 0 at
// the border and 1 where the flat top starts. Its slope gives the angle of
// incidence; Snell's law (n = 1.5) gives the refracted angle and the ray lands
// `thickness * tan(t1 - t2)` further in. The flat interior bends nothing, so
// it stays clear; the rim magnifies and compresses: lensing, not blur.

float sdRoundRect(float2 p, float2 center, float2 halfSize, float r)
{
    float2 q = abs(p - center) - (halfSize - r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// a shape as it takes part in a fusion: a panel hanging from the toolbar keeps
// only the side of the toolbar edge it hangs on, so it pours out of it
float clippedSD(int s, float2 p)
{
    float4 rc = rects[s];
    float2 halfSize = rc.zw * 0.5;
    float d = sdRoundRect(p, rc.xy + halfSize, halfSize, min(geo[s].x, min(halfSize.x, halfSize.y)));
    float side = fuse[s].z;
    return side != 0.0 ? max(d, (fuse[s].y - p.y) * side) : d;
}

// Distance to the outline of shape s melted (polynomial smooth union) with the
// ghosts: shapes of other widgets it touches, drawn by their own plates. Both
// plates evaluate the same field in screen space, so the joint is seamless.
// The material blends with the same weight, so it flows from one into the other.
float fusedSD(int s, float2 p, out float4 g, out float4 lk, out float4 tn)
{
    float d = clippedSD(s, p);
    g = geo[s];
    lk = look[s];
    tn = tints[s];
    float k = fuse[s].x;
    if (k <= 0.0)
        return d;
    [loop]
    for (int j = 0; j < (int)shapeCount; j++)
    {
        if (fuse[j].w < 0.5)
            continue;
        float dj = clippedSD(j, p);
        float h = saturate(0.5 + 0.5 * (d - dj) / k);
        d = lerp(d, dj, h) - k * h * (1.0 - h);
        g = lerp(g, geo[j], h);
        lk = lerp(lk, look[j], h);
        tn = lerp(tn, tints[j], h);
    }
    return d;
}

float fusedD(int s, float2 p)
{
    float4 g, lk, tn;
    return fusedSD(s, p, g, lk, tn);
}

// Two plates draw one melted body: each draws only its own side of the joint line. A
// shape hanging from another one (fuse.z != 0) stops at the line; the glass it hangs
// from leaves the hanging shape's side to it wherever that shape can reach (its width
// plus the neck), so a tall window (the dock under a preview) never draws the body twice.
bool otherPlatesSide(int s, float2 p)
{
    if (fuse[s].x <= 0.0)
        return false;
    if (fuse[s].z != 0.0)
        return (p.y - fuse[s].y) * fuse[s].z < 0.0;
    float k = fuse[s].x;
    [loop]
    for (int j = 0; j < (int)shapeCount; j++)
    {
        if (fuse[j].w < 0.5 || fuse[j].z == 0.0)
            continue;
        if ((p.y - fuse[j].y) * fuse[j].z >= 0.0 && p.x > rects[j].x - k && p.x < rects[j].x + rects[j].z + k)
            return true;
    }
    return false;
}

float luma(float3 c) { return dot(c, float3(0.2126, 0.7152, 0.0722)); }

#if DEBUG_BG
float hash21(float2 p) { p = frac(p * float2(123.34, 456.21)); p += dot(p, p + 45.32); return frac(p.x * p.y); }
float3 testScene(float2 s)
{
    // three zones across the screen: bright page, colourful photo-ish band, dark app
    float zone = s.x < 1500.0 ? 0.0 : (s.x < 2250.0 ? 1.0 : 2.0);
    float row = floor(s.y / 30.0);
    float fy = s.y - row * 30.0;
    float word = floor((s.x + hash21(float2(row, 7.0)) * 200.0) / 74.0);
    float wfill = frac((s.x + hash21(float2(row, 7.0)) * 200.0) / 74.0) < (0.35 + 0.5 * hash21(float2(word, row)));
    float glyph = (fy > 9.0 && fy < 21.0) * wfill * (frac(s.x / 9.0) < 0.6);
    if (zone < 0.5)
        return lerp(float3(0.96, 0.96, 0.95), float3(0.12, 0.12, 0.14), glyph);
    if (zone < 1.5)
    {
        float t = (s.x - 1500.0) / 750.0;
        float3 a = 0.5 + 0.45 * cos(6.2831 * (t + float3(0.0, 0.33, 0.67)) + s.y * 0.004);
        return lerp(a, 1.0 - a, glyph * 0.8);
    }
    return lerp(float3(0.07, 0.07, 0.085), float3(0.86, 0.86, 0.88), glyph);
}
float3 testSceneSoft(float2 s)
{
    float3 c = 0;
    [unroll] for (int k = 0; k < 9; k++)
        c += testScene(s + float2((k % 3) - 1, (k / 3) - 1) * 14.0);
    return c / 9.0;
}
#endif

float3 sampleBackdrop(float2 screenPx, float frost)
{
#if DEBUG_BG
    return lerp(testScene(screenPx), testSceneSoft(screenPx), frost);
#else
    float2 uv = (screenPx - regionOrigin) / regionSize;
    float3 sharp = sharpTex.SampleLevel(linearClamp, uv, 0).rgb;
    float3 soft = frostTex.SampleLevel(linearClamp, uv, 0).rgb;
    return lerp(sharp, soft, frost);
#endif
}

float3 sampleSoft(float2 screenPx)
{
#if DEBUG_BG
    return testSceneSoft(screenPx);
#else
    return frostTex.SampleLevel(linearClamp, (screenPx - regionOrigin) / regionSize, 0).rgb;
#endif
}

// derivative of the squircle height at x (in 0..1)
float squircleSlope(float x)
{
    float u = 1.0 - clamp(x, 0.015, 1.0);
    float u3 = u * u * u;
    float u4 = u3 * u;
    return u3 * pow(max(1.0 - u4, 1e-4), -0.75);
}

float3 screenBlend(float3 c, float a) { return 1.0 - (1.0 - c) * (1.0 - saturate(a)); }

float4 ps_glass(VSOut i) : SV_Target
{
    float2 p = i.pos.xy + surfaceOffset;   // surface px, pixel centres
    float4 outColor = 0;
#if DEBUG_BG
    float4 under = float4(testScene(windowOrigin + p), 1.0);
#endif

    [loop]
    for (int s = 0; s < (int)shapeCount; s++)
    {
        if (fuse[s].w > 0.5)
            continue; // a ghost: drawn by its own plate
        if (otherPlatesSide(s, p))
            continue;
        float4 rc = rects[s];
        float2 halfSize = rc.zw * 0.5;
        float2 center = rc.xy + halfSize;
        float radius = min(geo[s].x, min(halfSize.x, halfSize.y));
        float2 screenPx = windowOrigin + p;

        float4 mGeo, mLook, mTint;
        float d = fusedSD(s, p, mGeo, mLook, mTint);
        float opacity = mLook.w;
        bool fused = fuse[s].x > 0.0;
        float minSide = min(rc.z, rc.w);

        // far outside the glass even the widest shadow is below 1/255: skip the
        // backdrop reads (wide plates, e.g. a preview stage spanning the monitor)
        if (d > 160.0)
            continue;

        // how bright the scene right behind is (blurred), drives the adaptive parts
        float bgL = luma(sampleSoft(screenPx));

        // soft, low drop shadow (depth): a tight contact shade plus a wide ambient one.
        // A shadow reads on bright scenes; on dark ones it only darkens, so it is lighter there.
        float shadow = 0;
        {
            // panels (big shapes) get the shadow of a ~120 px shape, faded out before
            // the window edge so it never ends in a hard line; dock and bar unchanged
            float sm = min(minSide, 120.0);
            float dc = sdRoundRect(p - float2(0, 0.04 * sm), center, halfSize, radius);
            float da = sdRoundRect(p - float2(0, 0.12 * sm), center, halfSize, radius);
            float contact = exp(-max(dc, 0.0) / max(2.0, 0.06 * sm));
            float ambient = exp(-max(da, 0.0) / max(8.0, 0.30 * sm));
            shadow = (contact * 0.10 + ambient * 0.14) * lerp(0.7, 1.15, bgL) * opacity * step(0.0, d + 0.5);
            if (minSide > 120.0)
            {
                float2 sp = windowOrigin + p;
                float room = min(min(p.x, p.y),
                                 min(regionOrigin.y + regionSize.y - sp.y, rc.x * 2.0 + rc.z - p.x));
                shadow *= smoothstep(0.0, max(rc.x, 1.0), room);
            }
        }
        if (d > 1.0)
        {
            float4 c = float4(0, 0, 0, shadow * (1.0 - saturate(0.5 - d)));
            outColor = c + outColor * (1.0 - c.a);
            continue;
        }

        float bezel = max(mGeo.y, 2.0);                           // px
        // cannot exceed half the thickness of the shape (a melted body is as thick as its parts)
        float bezelEff = fused ? bezel : min(bezel, min(halfSize.x, halfSize.y));
        float refraction = mGeo.z;                                // 1 = slab as thick as the bezel is wide
        float dispersion = mGeo.w;
        float frost = mLook.x;
        float light = mLook.y;
        float lightAngle = mLook.z;

        // outward normal from the distance field
        float2 e = float2(0.75, 0.0);
        float2 n;
        if (fused)
            n = float2(fusedD(s, p + e.xy) - fusedD(s, p - e.xy), fusedD(s, p + e.yx) - fusedD(s, p - e.yx));
        else
            n = float2(
                sdRoundRect(p + e.xy, center, halfSize, radius) - sdRoundRect(p - e.xy, center, halfSize, radius),
                sdRoundRect(p + e.yx, center, halfSize, radius) - sdRoundRect(p - e.yx, center, halfSize, radius));
        n = normalize(n + 1e-6);

        float inside = max(-d, 0.0);
        float x = saturate(inside / bezelEff);                    // 0 at the border, 1 at the flat top
        float rim = 1.0 - x;

        // Snell refraction on the squircle bezel, matching a Cycles ray-traced slab
        // (n = 1.5, RMS 0.03 to 0.37 px): the ray lands T * h(x) * tan(t1 - t2) further in, with
        // slope = (T / B) * h'(x). `refraction` is T / B. The displacement is 0 on the border
        // (h = 0), peaks a little inside it and fades to 0 on the flat top.
        float thickness = bezelEff * refraction;                  // T, px
        float u = 1.0 - clamp(x, 0.015, 1.0);
        float hx = pow(max(1.0 - u * u * u * u, 0.0), 0.25);      // squircle height 0..1
        float t1 = atan(refraction * squircleSlope(x));
        float t2 = asin(sin(t1) / 1.5);
        float shift = thickness * hx * tan(t1 - t2) * (1.0 - smoothstep(0.80, 1.0, x));

        // the bent rim also scatters a little (a lens edge is never razor sharp);
        // the flat top keeps only the base frost, so the middle stays clear.
        // Frost above 0.3 (dense panels) is held to the flat top: the bezel keeps
        // the light frost of the dock, so the lens at the rim reads the same.
        // At frost <= 0.3 (dock, bar) this is exactly frost + 0.45 * rim^2.
        float frostRim = min(frost, 0.3);
        float f = saturate(lerp(frostRim, frost, smoothstep(0.55, 1.0, x)) + 0.45 * rim * rim);
        float2 dir = -n * shift;
        float disp = dispersion * rim * rim;                      // colour split only where the bend is strong
        float3 col;
        col.r = sampleBackdrop(screenPx + dir * (1.0 + disp), f).r;
        col.g = sampleBackdrop(screenPx + dir, f).g;
        col.b = sampleBackdrop(screenPx + dir * (1.0 - disp), f).b;

        // glass saturates what it shows, the thick rim more than the thin top
        float l = luma(col);
        col = max(lerp(l.xxx, col, 1.12 + 0.40 * rim), 0.0);

        // density: the base tint, plus more of it where the scene fights the ink
        // colour (a light tint means dark ink: thicken over dark scenes, and the
        // other way round). The glass stays clear where it does not need help.
        float4 tint = mTint;
        float mismatch = saturate(abs(bgL - luma(tint.rgb)) * 1.25 - 0.15);
        float density = saturate(tint.a + min(0.55, tint.a * 3.0) * mismatch * mismatch);
        col = lerp(col, tint.rgb, density);
        // the slab itself has a body: it pulls the scene a touch toward mid grey,
        // which is what makes clear glass visible over flat white or flat black
        col = lerp(col, 0.5, 0.06);

        // light and shade of the slab
        float2 L = float2(sin(lightAngle), -cos(lightAngle));
        float facing = dot(n, L);
        float lit = saturate(facing);
        float back = saturate(-facing);
        float rimSoft = pow(rim, 2.4);

        // inner shade on the side away from the light, and a faint darker ring
        // where the bezel turns away (gives thickness on bright scenes)
        col *= 1.0 - rimSoft * (0.05 + 0.10 * back) * (0.4 + 0.6 * bgL);

        // broad sheen on the lit side of the bezel, and its weaker reflection
        // on the opposite side (light that crossed the slab)
        float sheen = rimSoft * (0.40 * pow(lit, 1.5) + 0.18 * pow(back, 1.5)) * light;
        col = screenBlend(col, sheen);

        // crisp specular line just inside the border: the brightest thing on the glass
        float hairW = max(1.5, bezel * 0.09);
        float hair = saturate(1.0 - abs(d + hairW * 0.9) / hairW);
        float spec = hair * (0.35 + 0.65 * pow(abs(facing), 2.0) * (facing > 0.0 ? 1.0 : 0.7)) * light;
        col = screenBlend(col, spec * 0.95);

        // a hairline of shade right at the outer edge separates the glass from a
        // bright scene where a white highlight alone would vanish
        float edge = saturate(1.0 - abs(d + 0.35) / 0.9);
        col *= 1.0 - edge * 0.16 * bgL * (1.0 - 0.5 * lit);

        float coverage = saturate(0.5 - d) * opacity;
        float4 c = float4(saturate(col) * coverage, coverage);
        float4 sh = float4(0, 0, 0, shadow * (1.0 - coverage));
        outColor = c + sh * (1.0 - c.a) + outColor * (1.0 - saturate(c.a + sh.a));
    }

#if DEBUG_BG
    outColor = outColor + under * (1.0 - outColor.a);
#endif
    return outColor;
}
