#version 450
// Runtime FMV Edge-Directed Upscaler (FSR 1.0 EASU + Moflex Deblock + Resolution-Scaled RCAS)
// Runs on the 3DS top screen during active 30 FPS Moflex / Y2R video playback when resolution > 1x.
// Compiled via naga (glsl-in -> spv-out) and converted to GLSL 330 for OpenGL via `vulkan_frag_to_gl330`:
//   binding 0: top_screen (SAMPLED_IMAGE)
//   binding 1: bot_screen (SAMPLED_IMAGE, unused)
//   binding 2: screen_sampler (SAMPLER)

layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 colour;

layout(set = 0, binding = 0) uniform texture2D top_screen;
layout(set = 0, binding = 1) uniform texture2D bot_screen;
layout(set = 0, binding = 2) uniform sampler screen_sampler;

layout(push_constant) uniform FmvCrop {
    vec4 top_area;
    vec4 top_bounds;
    vec4 bot_area;
    vec4 bot_bounds;
    float scale;
    float pad0;
    int pad1;
    int mode;
} crop;

float luma(vec3 c) {
    return dot(c, vec3(0.25, 0.50, 0.25));
}

float max3(vec3 c) {
    return max(c.r, max(c.g, c.b));
}

vec3 sample_mv(vec2 fp, vec2 off, vec2 step_uv) {
    vec2 at = crop.top_area.xy + (fp + off + 0.5) * step_uv;
    return textureLod(
        sampler2D(top_screen, screen_sampler),
        clamp(at, crop.top_bounds.xy, crop.top_bounds.zw),
        0.0
    ).rgb;
}

void easu_set(
    inout vec2 dir,
    inout float len,
    float w,
    float lB,
    float lD,
    float lE,
    float lF,
    float lH
) {
    float dc = lF - lD;
    float lenX = max(abs(lF - lE), abs(lE - lD));
    lenX = (lenX > 1e-5) ? clamp(abs(dc) / lenX, 0.0, 1.0) : 0.0;
    lenX = lenX * lenX;

    float dy = lH - lB;
    float lenY = max(abs(lH - lE), abs(lE - lB));
    lenY = (lenY > 1e-5) ? clamp(abs(dy) / lenY, 0.0, 1.0) : 0.0;
    lenY = lenY * lenY;

    dir += vec2(dc, dy) * w;
    len += (lenX + lenY) * 0.5 * w;
}

void easu_tap(
    inout vec3 aC,
    inout float aW,
    vec2 off,
    vec2 dir,
    vec2 len2,
    float lob,
    float clp,
    vec3 c
) {
    vec2 v = vec2(
        off.x * dir.x + off.y * dir.y,
        off.y * dir.x - off.x * dir.y
    ) * len2;
    float d2 = min(dot(v, v), clp);
    float wB = (2.0 / 5.0) * d2 - 1.0;
    float wA = lob * d2 - 1.0;
    wB = wB * wB;
    wA = wA * wA;
    wB = (25.0 / 16.0) * wB - (25.0 / 16.0 - 1.0);
    float w = wB * wA;
    aC += c * w;
    aW += w;
}

void main() {
    // 3DS top-screen Moflex FMVs are decoded at 400x240 logical pixels.
    const vec2 MV_SIZE = vec2(400.0, 240.0);
    vec2 step_uv = crop.top_area.zw / MV_SIZE;
    vec2 pp = uv * MV_SIZE - 0.5;
    vec2 fp = floor(pp);
    vec2 f = pp - fp;

    // Exact 12-tap FSR 1.0 EASU stencil on true 400x240 movie pixel centers:
    //       b  c
    //    e  f  g  h
    //    i  j  k  l
    //       n  o
    vec3 b = sample_mv(fp, vec2( 0.0, -1.0), step_uv);
    vec3 c = sample_mv(fp, vec2( 1.0, -1.0), step_uv);
    vec3 e = sample_mv(fp, vec2(-1.0,  0.0), step_uv);
    vec3 f0 = sample_mv(fp, vec2( 0.0,  0.0), step_uv);
    vec3 g = sample_mv(fp, vec2( 1.0,  0.0), step_uv);
    vec3 h = sample_mv(fp, vec2( 2.0,  0.0), step_uv);
    vec3 i = sample_mv(fp, vec2(-1.0,  1.0), step_uv);
    vec3 j = sample_mv(fp, vec2( 0.0,  1.0), step_uv);
    vec3 k = sample_mv(fp, vec2( 1.0,  1.0), step_uv);
    vec3 l = sample_mv(fp, vec2( 2.0,  1.0), step_uv);
    vec3 n = sample_mv(fp, vec2( 0.0,  2.0), step_uv);
    vec3 o = sample_mv(fp, vec2( 1.0,  2.0), step_uv);

    float lb = luma(b);
    float lc = luma(c);
    float le = luma(e);
    float lf = luma(f0);
    float lg = luma(g);
    float lh = luma(h);
    float li = luma(i);
    float lj = luma(j);
    float lk = luma(k);
    float ll = luma(l);
    float ln = luma(n);
    float lo = luma(o);

    vec2 dir = vec2(0.0);
    float len = 0.0;
    easu_set(dir, len, (1.0 - f.x) * (1.0 - f.y), lb, le, lf, lg, lj);
    easu_set(dir, len, f.x * (1.0 - f.y),         lc, lf, lg, lh, lk);
    easu_set(dir, len, (1.0 - f.x) * f.y,         lf, li, lj, lk, ln);
    easu_set(dir, len, f.x * f.y,                 lg, lj, lk, ll, lo);

    float dir_r = dot(dir, dir);
    if (dir_r < 1e-6) {
        dir = vec2(1.0, 0.0);
        len = 0.0;
    } else {
        dir *= inversesqrt(dir_r);
    }

    vec3 c_min = min(min(f0, g), min(j, k));
    vec3 c_max = max(max(f0, g), max(j, k));
    float contrast = max3(c_max - c_min);

    // Damp directional stretching on flat low-contrast Moflex macroblock areas so skies
    // and smooth gradients stay silky without directional block streaking.
    float flat_gate = smoothstep(0.025, 0.11, contrast);
    len = clamp(len * len * flat_gate, 0.0, 1.0);

    float stretch = dot(dir, dir) / max(abs(dir.x), abs(dir.y));
    vec2 len2 = vec2(1.0 + (stretch - 1.0) * len, 1.0 - 0.5 * len);
    float lob = 0.5 + ((0.25 - 0.04) - 0.5) * len;
    float clp = 1.0 / lob;

    vec3 aC = vec3(0.0);
    float aW = 0.0;
    easu_tap(aC, aW, vec2( 0.0, -1.0) - f, dir, len2, lob, clp, b);
    easu_tap(aC, aW, vec2( 1.0, -1.0) - f, dir, len2, lob, clp, c);
    easu_tap(aC, aW, vec2(-1.0,  0.0) - f, dir, len2, lob, clp, e);
    easu_tap(aC, aW, vec2( 0.0,  0.0) - f, dir, len2, lob, clp, f0);
    easu_tap(aC, aW, vec2( 1.0,  0.0) - f, dir, len2, lob, clp, g);
    easu_tap(aC, aW, vec2( 2.0,  0.0) - f, dir, len2, lob, clp, h);
    easu_tap(aC, aW, vec2(-1.0,  1.0) - f, dir, len2, lob, clp, i);
    easu_tap(aC, aW, vec2( 0.0,  1.0) - f, dir, len2, lob, clp, j);
    easu_tap(aC, aW, vec2( 1.0,  1.0) - f, dir, len2, lob, clp, k);
    easu_tap(aC, aW, vec2( 2.0,  1.0) - f, dir, len2, lob, clp, l);
    easu_tap(aC, aW, vec2( 0.0,  2.0) - f, dir, len2, lob, clp, n);
    easu_tap(aC, aW, vec2( 1.0,  2.0) - f, dir, len2, lob, clp, o);

    vec3 easu_col = clamp(aC / max(aW, 1e-5), c_min, c_max);
    vec3 c_lo = mix(mix(f0, g, f.x), mix(j, k, f.x), f.y);

    // Subtle Moflex deblock in very smooth regions (contrast < 0.055): softly blend
    // toward the wider 8-neighbor surround to smooth 8x8 block seams in skies/gradients.
    vec3 ring_avg = (b + c + e + h + i + l + n + o) * 0.125;
    float deblock_w = (1.0 - smoothstep(0.015, 0.06, contrast)) * 0.28;
    vec3 base_col = mix(easu_col, mix(easu_col, ring_avg, 0.5), deblock_w);

    // Resolution-scaled contrast-adaptive sharpening (RCAS-style), strictly clamped to
    // [c_min, c_max] for zero haloing/ringing and gated off in flat noisy areas.
    float sharp_amt = clamp((crop.scale - 1.0) * 0.24, 0.0, 0.78);
    float sharp_gate = smoothstep(0.035, 0.14, contrast);
    vec3 out_col = clamp(base_col + (easu_col - c_lo) * (sharp_amt * sharp_gate), c_min, c_max);

    // Preserve native high-res (2x..6x) subtitles/UI overlays drawn on top of an FMV:
    // movie pixels (nearest or bilinear) always lie inside [c_min, c_max], while crisp
    // high-res sub-pixel strokes spike outside [c_min, c_max].
    vec2 at_hi = clamp(crop.top_area.xy + uv * crop.top_area.zw, crop.top_bounds.xy, crop.top_bounds.zw);
    vec3 c_hi = textureLod(sampler2D(top_screen, screen_sampler), at_hi, 0.0).rgb;
    vec3 outside = max(c_min - c_hi, c_hi - c_max);
    float overlay_w = smoothstep(0.05, 0.14, max3(outside));
    out_col = mix(out_col, c_hi, overlay_w);

    colour = vec4(clamp(out_col, 0.0, 1.0), 1.0);
}
