// Liquid glass for Seelen UI widgets.
//
// The backdrop (what is behind the widget, without any Seelen window in it)
// arrives as a texture. Every shape is a rounded rectangle; inside it the
// backdrop is seen through a curved rim that bends it (refraction), splits it
// slightly by colour at the very edge (dispersion), softens it (frost) and
// catches a light along the border (specular rim).

#define MAX_SHAPES 8

cbuffer Frame : register(b0)
{
    float2 windowOrigin;   // screen px of the surface top-left
    float2 regionOrigin;   // screen px of the backdrop texture top-left
    float2 regionSize;     // backdrop texture size in px
    float shapeCount;
    float time;
    float4 rects[MAX_SHAPES];   // x, y, w, h in surface px
    float4 geo[MAX_SHAPES];     // radius, bevel, refraction, dispersion
    float4 look[MAX_SHAPES];    // frost, light, light angle (rad), opacity
    float4 tints[MAX_SHAPES];   // straight rgba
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

float sdRoundRect(float2 p, float2 center, float2 halfSize, float r)
{
    float2 q = abs(p - center) - (halfSize - r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float3 sampleBackdrop(float2 screenPx, float frost)
{
    float2 uv = (screenPx - regionOrigin) / regionSize;
    float3 sharp = sharpTex.SampleLevel(linearClamp, uv, 0).rgb;
    float3 soft = frostTex.SampleLevel(linearClamp, uv, 0).rgb;
    return lerp(sharp, soft, frost);
}

float4 ps_glass(VSOut i) : SV_Target
{
    float2 p = i.pos.xy;   // surface px, pixel centres
    float4 outColor = 0;

    [loop]
    for (int s = 0; s < (int)shapeCount; s++)
    {
        float4 rc = rects[s];
        float2 halfSize = rc.zw * 0.5;
        float2 center = rc.xy + halfSize;
        float radius = min(geo[s].x, min(halfSize.x, halfSize.y));
        float d = sdRoundRect(p, center, halfSize, radius);
        if (d > 1.0)
            continue;

        float bevel = max(geo[s].y, 1.0);
        float refraction = geo[s].z;
        float dispersion = geo[s].w;
        float frost = look[s].x;
        float light = look[s].y;
        float lightAngle = look[s].z;
        float opacity = look[s].w;

        // outward normal from the distance field
        float2 e = float2(0.75, 0.0);
        float2 n = float2(
            sdRoundRect(p + e.xy, center, halfSize, radius) - sdRoundRect(p - e.xy, center, halfSize, radius),
            sdRoundRect(p + e.yx, center, halfSize, radius) - sdRoundRect(p - e.yx, center, halfSize, radius));
        n = normalize(n + 1e-6);

        // 0 on the border, 1 where the flat top of the glass starts
        float t = saturate(-d / bevel);
        // slope of a quarter-circle rim: steep at the border, flat inside
        float slope = 1.0 - sqrt(1.0 - (1.0 - t) * (1.0 - t));
        float shift = refraction * bevel * slope;

        float2 screenPx = windowOrigin + p;
        float2 dir = -n * shift;
        float3 col;
        col.r = sampleBackdrop(screenPx + dir * (1.0 + dispersion), frost).r;
        col.g = sampleBackdrop(screenPx + dir, frost).g;
        col.b = sampleBackdrop(screenPx + dir * (1.0 - dispersion), frost).b;

        // tint wash
        float4 tint = tints[s];
        col = lerp(col, tint.rgb, tint.a);

        // light: a soft sheen on the lit rim, a crisp hairline on the border,
        // and a weaker bounce on the opposite side
        float2 L = float2(sin(lightAngle), -cos(lightAngle));
        float facing = dot(n, L);
        float rim = pow(1.0 - t, 3.0);
        float sheen = rim * saturate(facing) * 0.55;
        float bounce = rim * saturate(-facing) * 0.22;
        float hairline = saturate(1.0 - abs(d + 0.9) / 0.9);
        float edge = hairline * (0.35 + 0.65 * saturate(facing)) + hairline * 0.25 * saturate(-facing);
        col += (sheen + bounce + edge * 0.6) * light;

        // a faint darkening deep in the rim keeps the shape readable on white
        col *= 1.0 - rim * 0.06;

        float coverage = saturate(0.5 - d) * opacity;
        float4 c = float4(saturate(col) * coverage, coverage);
        outColor = c + outColor * (1.0 - c.a);
    }

    return outColor;
}
