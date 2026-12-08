#version 450
// Unified 16:9 Single-Screen Frontend Hub Presenter:
//   layout_kind == 0 (ModeSelect):
//     Lifts KIU's native bottom-screen interlocking mode buttons (`Solo / StreetPass /
//     Vault / Together / Options / Back / AR / Manual`) at 1:1 pixel aspect over its
//     full-width pastel backdrop, and composites KIU's native top-screen undulating
//     black-wave description banner along the bottom.
//   layout_kind == 1 (SoloHub — Option B Perimeter Frame):
//     Displays the full-bleed 16:9 3D Sanctuary camera (with KIU's native Total Hearts
//     pouch relocated at 1:1 aspect to top-left and lower-right black swirl omitted),
//     framed around the perimeter by KIU's 7 repurposed bottom-screen station sprites.
//   layout_kind == 2 (FileSelect — Option A Vertical Connected Speech-Bubble Stack):
//     Displays KIU's full-bleed lined rainbow parchment + outer ink filigree + centered
//     1:1 Speech-Bubble Summary above the 3 leather-bound Tomes (`I / II / III`), with
//     KIU's native speech-bubble pointer tail connecting into the selected Tome.
//   layout_kind == 3 (WeaponSelect — Unified 16:9 Gear Hub, Category Select, & Armory):
//     Displays KIU's full-bleed 16:9 rose-damask & crimson-thorn stage with right-aligned
//     weapon inspector / showcase and left-aligned 1:1 interactive Armory panel (`pad0` =
//     `bot_x0`, `pad1` = `bot_scale`), analytically chroma-keyed from `#FF00FF`.
//   layout_kind == 4 (Pause):
//     In-battle Pause menu / Options / Photo mode.
//   layout_kind == 5 (NewFileProfile — 16:9 Side-by-Side Profile Card + Controls):
//     Displays KIU's full-bleed lined rainbow parchment with the Profile Card anchored
//     on the left (`wx ≈ 6..228`) and either chroma-keyed `#00FFFF` `YES / NO` pills +
//     bottom-left `Back` (`pad0 < 1.5`) or a gilded 4:3 framed card (`180x135` at
//     `(238, 37)`) for Birthday Entry (`pad0 == 2`) & Notice dialogs (`pad0 == 3`).
//   layout_kind == 6 (Together — Unified 16:9 Multiplayer Menus, Practice Range, HUD & Results):
//     `pad0` selects the active Together scene (`0..=10`), `pad1` carries scene flags
//     (bit 0: hide compact team HP strips on Live Multiplayer Combat HUD).
// Compiled via naga (glsl-in -> spv-out):
//   binding 0: top_screen (SAMPLED_IMAGE)
//   binding 1: bot_screen (SAMPLED_IMAGE)
//   binding 2: screen_sampler (SAMPLER)

layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 colour;

layout(set = 0, binding = 0) uniform texture2D top_screen;
layout(set = 0, binding = 1) uniform texture2D bot_screen;
layout(set = 0, binding = 2) uniform sampler screen_sampler;

layout(push_constant) uniform HubCrop {
    vec4 top_area;
    vec4 top_bounds;
    vec4 bot_area;
    vec4 bot_bounds;
    float pad0;
    float pad1;
    int layout_kind;
    int mode;
} crop;

vec3 sample_top(vec2 local_uv, vec2 local_duv) {
    vec2 at = crop.top_area.xy + local_uv * crop.top_area.zw;
    vec2 size = vec2(textureSize(sampler2D(top_screen, screen_sampler), 0));
    vec2 covered = abs(local_duv * crop.top_area.zw) * size;
    if (max(covered.x, covered.y) <= 1.001) {
        vec2 texel = at * size;
        if (crop.mode == 1) {
            at = (floor(texel) + 0.5) / size;
        } else if (crop.mode == 2) {
            vec2 scale = 1.0 / max(covered, vec2(1e-6));
            vec2 centred = texel - 0.5;
            vec2 blend = clamp((fract(centred) - 0.5) * scale + 0.5, 0.0, 1.0);
            at = (floor(centred) + 0.5 + blend) / size;
        }
        return textureLod(sampler2D(top_screen, screen_sampler), clamp(at, crop.top_bounds.xy, crop.top_bounds.zw), 0.0).rgb;
    }
    vec2 smooth_taps = vec2(
        covered.x > 1.001 ? clamp(ceil(covered.x * 0.5), 2.0, 4.0) : 1.0,
        covered.y > 1.001 ? clamp(ceil(covered.y * 0.5), 2.0, 4.0) : 1.0
    );
    ivec2 taps = (crop.mode == 0)
        ? ivec2(smooth_taps)
        : ivec2(clamp(ceil(covered), 1.0, 4.0));
    if (taps == ivec2(1, 1)) {
        return textureLod(sampler2D(top_screen, screen_sampler), clamp(at, crop.top_bounds.xy, crop.top_bounds.zw), 0.0).rgb;
    }
    vec3 sum = vec3(0.0);
    for (int y = 0; y < taps.y; y++) {
        for (int x = 0; x < taps.x; x++) {
            vec2 offset = ((vec2(x, y) + 0.5) / vec2(taps) - 0.5) * covered / size;
            sum += textureLod(sampler2D(top_screen, screen_sampler), clamp(at + offset, crop.top_bounds.xy, crop.top_bounds.zw), 0.0).rgb;
        }
    }
    return sum / float(taps.x * taps.y);
}

vec3 sample_bot(vec2 local_uv, vec2 local_duv) {
    vec2 at = crop.bot_area.xy + local_uv * crop.bot_area.zw;
    vec2 size = vec2(textureSize(sampler2D(bot_screen, screen_sampler), 0));
    vec2 covered = abs(local_duv * crop.bot_area.zw) * size;
    if (max(covered.x, covered.y) <= 1.001) {
        vec2 texel = at * size;
        if (crop.mode == 1) {
            at = (floor(texel) + 0.5) / size;
        } else if (crop.mode == 2) {
            vec2 scale = 1.0 / max(covered, vec2(1e-6));
            vec2 centred = texel - 0.5;
            vec2 blend = clamp((fract(centred) - 0.5) * scale + 0.5, 0.0, 1.0);
            at = (floor(centred) + 0.5 + blend) / size;
        }
        return textureLod(sampler2D(bot_screen, screen_sampler), clamp(at, crop.bot_bounds.xy, crop.bot_bounds.zw), 0.0).rgb;
    }
    vec2 smooth_taps = vec2(
        covered.x > 1.001 ? clamp(ceil(covered.x * 0.5), 2.0, 4.0) : 1.0,
        covered.y > 1.001 ? clamp(ceil(covered.y * 0.5), 2.0, 4.0) : 1.0
    );
    ivec2 taps = (crop.mode == 0)
        ? ivec2(smooth_taps)
        : ivec2(clamp(ceil(covered), 1.0, 4.0));
    if (taps == ivec2(1, 1)) {
        return textureLod(sampler2D(bot_screen, screen_sampler), clamp(at, crop.bot_bounds.xy, crop.bot_bounds.zw), 0.0).rgb;
    }
    vec3 sum = vec3(0.0);
    for (int y = 0; y < taps.y; y++) {
        for (int x = 0; x < taps.x; x++) {
            vec2 offset = ((vec2(x, y) + 0.5) / vec2(taps) - 0.5) * covered / size;
            sum += textureLod(sampler2D(bot_screen, screen_sampler), clamp(at + offset, crop.bot_bounds.xy, crop.bot_bounds.zw), 0.0).rgb;
        }
    }
    return sum / float(taps.x * taps.y);
}

vec3 sample_bot_fast(vec2 local_uv) {
    vec2 at = clamp(crop.bot_area.xy + local_uv * crop.bot_area.zw, crop.bot_bounds.xy, crop.bot_bounds.zw);
    return textureLod(sampler2D(bot_screen, screen_sampler), at, 0.0).rgb;
}

vec3 sample_top_fast(vec2 local_uv) {
    vec2 at = clamp(crop.top_area.xy + local_uv * crop.top_area.zw, crop.top_bounds.xy, crop.top_bounds.zw);
    return textureLod(sampler2D(top_screen, screen_sampler), at, 0.0).rgb;
}

float max3(vec3 c) {
    return max(c.r, max(c.g, c.b));
}

float min3(vec3 c) {
    return min(c.r, min(c.g, c.b));
}

float sdf_round_rect(vec2 p, vec2 bmin, vec2 bmax, float r) {
    vec2 center = 0.5 * (bmin + bmax);
    vec2 half_sz = 0.5 * (bmax - bmin);
    vec2 q = abs(p - center) - (half_sz - vec2(r));
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

void comp_card(
    inout vec3 col,
    vec2 p,
    vec2 dp,
    vec2 dst_min,
    vec2 dst_max,
    vec2 src_min,
    vec2 src_max,
    bool from_bot,
    float rad,
    vec4 border_col,
    float border_w,
    float shadow_alpha
) {
    float dist = sdf_round_rect(p, dst_min, dst_max, rad);
    if (shadow_alpha > 0.0) {
        float sdist = sdf_round_rect(p - vec2(0.0, 2.2), dst_min, dst_max, rad) - 1.0;
        if (sdist > 0.0 && sdist < 7.0) {
            float sh = (1.0 - smoothstep(0.0, 7.0, sdist)) * shadow_alpha;
            col *= (1.0 - sh);
        }
    }
    float aa = max(dp.x, dp.y) * 0.75;
    if (border_w > 0.0 && border_col.a > 0.0) {
        float bmask = 1.0 - smoothstep(border_w - aa, border_w + aa, dist);
        if (bmask > 0.0) {
            col = mix(col, border_col.rgb, bmask * border_col.a);
        }
    }
    float cmask = 1.0 - smoothstep(-aa, aa, dist);
    if (cmask > 0.0) {
        vec2 local = clamp((p - dst_min) / max(dst_max - dst_min, vec2(1e-4)), vec2(0.0), vec2(1.0));
        vec2 src_scale = from_bot ? vec2(320.0, 240.0) : vec2(400.0, 240.0);
        vec2 suv = mix(src_min / src_scale, src_max / src_scale, local);
        vec2 sduv = dp / max(dst_max - dst_min, vec2(1e-4)) * ((src_max - src_min) / src_scale);
        vec3 sc = from_bot ? sample_bot(suv, sduv) : sample_top(suv, sduv);
        col = mix(col, sc, cmask);
    }
}

void comp_glass_box(
    inout vec3 col,
    vec2 p,
    vec2 dp,
    vec2 dst_min,
    vec2 dst_max,
    float rad,
    vec4 fill_col,
    vec4 border_col,
    float border_w
) {
    float dist = sdf_round_rect(p, dst_min, dst_max, rad);
    float sdist = sdf_round_rect(p - vec2(0.0, 1.5), dst_min, dst_max, rad) - 0.5;
    if (sdist > 0.0 && sdist < 5.0) {
        col *= (1.0 - (1.0 - smoothstep(0.0, 5.0, sdist)) * 0.35);
    }
    float aa = max(dp.x, dp.y) * 0.75;
    float fmask = 1.0 - smoothstep(-aa, aa, dist);
    if (fmask > 0.0) {
        col = mix(col, fill_col.rgb, fmask * fill_col.a);
    }
    if (border_w > 0.0) {
        float ring = (1.0 - smoothstep(border_w - aa, border_w + aa, dist)) - fmask;
        if (ring > 0.0) {
            col = mix(col, border_col.rgb, clamp(ring, 0.0, 1.0) * border_col.a);
        }
    }
}

float key_pastel_alpha(vec3 c) {
    float lum = (c.r + c.g + c.b) / 3.0;
    float chroma = max3(c) - min3(c);
    bool warm_cream = (c.r > 0.88 && c.g > 0.80 && c.b < 0.72);
    if (warm_cream) {
        return 1.0;
    }
    if (lum > 0.84 && chroma < 0.20) {
        return smoothstep(0.91, 0.82, lum);
    }
    if (lum > 0.80 && c.b > 0.80 && (c.r > 0.78 || c.g > 0.82)) {
        return smoothstep(0.88, 0.78, lum);
    }
    return 1.0;
}

float key_parchment_alpha(vec3 c) {
    if (c.r > 0.84 && c.g > 0.80 && c.b > 0.62 && (c.r - c.b) < 0.34) {
        return smoothstep(0.92, 0.81, (c.r + c.g) * 0.5);
    }
    return 1.0;
}

void comp_keyed(
    inout vec3 col,
    vec2 p,
    vec2 dp,
    vec2 dst_min,
    vec2 dst_max,
    vec2 src_min,
    vec2 src_max,
    bool from_bot,
    int key_mode
) {
    if (p.x < dst_min.x || p.x > dst_max.x || p.y < dst_min.y || p.y > dst_max.y) {
        return;
    }
    vec2 local = (p - dst_min) / max(dst_max - dst_min, vec2(1e-4));
    vec2 src_scale = from_bot ? vec2(320.0, 240.0) : vec2(400.0, 240.0);
    vec2 suv = mix(src_min / src_scale, src_max / src_scale, local);
    vec2 sduv = dp / max(dst_max - dst_min, vec2(1e-4)) * ((src_max - src_min) / src_scale);
    vec3 sc = from_bot ? sample_bot(suv, sduv) : sample_top(suv, sduv);
    float a = 1.0;
    if (key_mode == 0) {
        a = key_pastel_alpha(sc);
    } else if (key_mode == 1) {
        a = key_parchment_alpha(sc);
    } else if (key_mode == 2) {
        bool is_cream = (sc.r > 0.86 && sc.g > 0.82 && sc.b > 0.66);
        bool is_swirl = (sc.r < 0.27 && sc.g < 0.14 && sc.b < 0.11);
        if (is_cream || is_swirl) {
            a = 0.0;
        }
    } else if (key_mode == 3) {
        if (sc.r > 0.36 && sc.r < 0.72 && sc.g > 0.32 && sc.g < 0.68 && sc.b > 0.25 && sc.b < 0.60
            && (sc.r - sc.b) < 0.16 && abs(sc.r - sc.g) < 0.10) {
            a = 0.0;
        }
    } else if (key_mode == 4) {
        float lum = (sc.r + sc.g + sc.b) / 3.0;
        a = smoothstep(0.45, 0.28, lum);
    } else if (key_mode == 5) {
        float lum = (sc.r + sc.g + sc.b) / 3.0;
        a = smoothstep(0.67, 0.84, lum);
        sc = vec3(1.0);
    } else if (key_mode == 6) {
        float lum = (sc.r + sc.g + sc.b) / 3.0;
        float chroma = max3(sc) - min3(sc);
        if (lum > 0.45 && lum < 0.84 && chroma < 0.12) {
            a = 0.0;
        }
    } else if (key_mode == 7) {
        // Players red/black Back arrow over yellow-lined parchment
        float lum = (sc.r + sc.g + sc.b) / 3.0;
        if (lum > 0.62 && sc.g > 0.50) {
            a = smoothstep(0.76, 0.58, lum);
        }
    }
    col = mix(col, sc, a);
}

vec3 together_parchment_bg(vec2 p, vec2 dp, float W, bool draw_flourishes) {
    if (p.y >= 209.0) {
        if (p.x >= 80.0 && p.x <= 346.66666 && p.y >= 213.0) {
            vec2 suv = vec2((66.66666 + (p.x - 80.0)) / 400.0, p.y / 240.0);
            return sample_top(suv, dp / vec2(400.0, 240.0));
        }
        return vec3(0.0);
    }
    float t = clamp(p.y / 209.0, 0.0, 1.0);
    vec3 col = vec3(1.0, 1.0 - 0.063 * pow(t, 1.15), 0.984 - 0.227 * pow(t, 1.2));
    float line_phase = mod(p.y, 7.0);
    if (line_phase > 3.0 && line_phase < 3.6) {
        col -= vec3(0.05, 0.06, 0.075);
    }
    if (draw_flourishes) {
        if ((p.x < 27.5 && p.y < 153.0) || (p.x < 75.0 && p.y >= 153.0)) {
            vec3 fl = sample_top(p / vec2(400.0, 240.0), dp / vec2(400.0, 240.0));
            col = mix(col, fl, key_parchment_alpha(fl));
        }
        if (p.x > W - 62.0) {
            float tx = 338.0 + (p.x - (W - 62.0));
            if (!(tx < 373.0 && p.y < 27.0)) {
                vec3 rf = sample_top(vec2(tx / 400.0, p.y / 240.0), dp / vec2(400.0, 240.0));
                col = mix(col, rf, key_parchment_alpha(rf));
            }
        }
    }
    return clamp(col, 0.0, 1.0);
}

vec3 together_lobby_bg(vec2 p) {
    vec3 col = vec3(1.0, 0.988, 0.875);
    float line_phase = mod(p.y, 7.0);
    if (line_phase > 3.0 && line_phase < 3.6) {
        col -= vec3(0.04, 0.045, 0.055);
    }
    return col;
}

vec3 together_sanctuary_bg(vec2 p, vec2 dp, float W) {
    if (p.y >= 216.0) {
        if (p.x >= 80.0 && p.x <= 346.66666) {
            vec2 suv = vec2((66.66666 + (p.x - 80.0)) / 400.0, (214.0 + (p.y - 216.0)) / 240.0);
            return sample_top(suv, dp / vec2(400.0, 240.0));
        }
        return vec3(0.0);
    }
    vec2 suv = vec2(p.x / W, (p.y / 216.0) * (207.0 / 240.0));
    vec3 col = sample_top(suv, dp / vec2(W, 250.0));
    if (p.y > 195.0) {
        float fade = smoothstep(195.0, 216.0, p.y);
        col *= (1.0 - fade);
    }
    return col;
}

bool together_bot_is_black() {
    float m = max3(sample_bot_fast(vec2(40.0 / 320.0, 40.0 / 240.0)));
    m = max(m, max3(sample_bot_fast(vec2(280.0 / 320.0, 40.0 / 240.0))));
    m = max(m, max3(sample_bot_fast(vec2(160.0 / 320.0, 120.0 / 240.0))));
    m = max(m, max3(sample_bot_fast(vec2(160.0 / 320.0, 210.0 / 240.0))));
    return m < 0.03;
}

bool is_modal_cream(vec3 c) {
    return c.r > 0.90 && c.g > 0.86 && c.b > 0.70 && (c.r - c.b) < 0.25;
}

bool together_bot_is_modal() {
    // KIU modal boxes ("Join room?", "This will close the room?", "Please wait...",
    // "Select the number of players.") have a dark top/bottom border at x=160, y~15..22
    // and y~216..226, plus uniform warm cream across the upper-left/upper-right interior.
    float top_b = min(
        max3(sample_bot_fast(vec2(160.0 / 320.0, 14.0 / 240.0))),
        min(
            max3(sample_bot_fast(vec2(160.0 / 320.0, 18.0 / 240.0))),
            max3(sample_bot_fast(vec2(160.0 / 320.0, 22.0 / 240.0)))
        )
    );
    float bot_b = min(
        max3(sample_bot_fast(vec2(160.0 / 320.0, 217.0 / 240.0))),
        min(
            max3(sample_bot_fast(vec2(160.0 / 320.0, 222.0 / 240.0))),
            max3(sample_bot_fast(vec2(160.0 / 320.0, 227.0 / 240.0)))
        )
    );
    vec3 tl = sample_bot_fast(vec2(48.0 / 320.0, 48.0 / 240.0));
    vec3 tr = sample_bot_fast(vec2(272.0 / 320.0, 48.0 / 240.0));
    vec3 ml = sample_bot_fast(vec2(48.0 / 320.0, 124.0 / 240.0));
    vec3 mr = sample_bot_fast(vec2(272.0 / 320.0, 124.0 / 240.0));
    return top_b < 0.22 && bot_b < 0.22
        && is_modal_cream(tl) && is_modal_cream(tr) && is_modal_cream(ml) && is_modal_cream(mr);
}

void comp_centered_modal(inout vec3 col, vec2 p, vec2 dp, float W, float H) {
    col *= 0.42;
    vec2 card_size = vec2(256.0, 192.0);
    vec2 card_min = vec2((W - card_size.x) * 0.5, (H - card_size.y) * 0.5);
    vec2 card_max = card_min + card_size;
    comp_card(
        col, p, dp,
        card_min, card_max,
        vec2(0.0, 0.0), vec2(320.0, 240.0),
        true, 5.0, vec4(0.92, 0.80, 0.46, 1.0), 2.2, 0.58
    );
}

void main() {
    const float W = 426.66666;
    const float H = 240.0;
    vec2 p = uv * vec2(W, H);
    vec2 dp = max(fwidth(p), vec2(0.05));
    vec2 duv = dp / vec2(W, H);

    if (crop.layout_kind == 0) {
        // ModeSelect:
        // 1. Native Top-Screen lined parchment + color-shifting wings/vines + undulating
        //    black bottom wave + 1:1 white description blurb (with redundant top-left
        //    header omitted in `adjust_mode_top`).
        vec3 col = sample_top(uv, duv);

        // 2. Superimpose KIU's lifted 1:1 bottom-screen mode buttons keyed from `#0000FF`,
        //    normalized against `(4, 4)` so full-screen fades transition seamlessly.
        vec3 ref_bg = sample_bot_fast(vec2(4.0 / W, 4.0 / H));
        float ref_blue = ref_bg.b - max(ref_bg.r, ref_bg.g);
        if (ref_blue > 0.05 && p.y < 202.0) {
            vec3 b_col = sample_bot(uv, duv);
            vec3 c_norm = clamp((b_col - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
            float bg_amt = clamp(
                (c_norm.b - max(1.45 * c_norm.r, 1.65 * c_norm.g) - 0.06) / 0.94,
                0.0,
                1.0
            );
            float fg_a = (1.0 - bg_amt) * clamp(ref_blue, 0.0, 1.0);
            vec3 premul_fg = clamp(c_norm - bg_amt * vec3(0.0, 0.0, 1.0), 0.0, 1.0) * clamp(ref_blue, 0.0, 1.0);
            col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
        }
        colour = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
    }

    if (crop.layout_kind == 2) {
        // FileSelect (Option A — Vertical Connected Speech-Bubble Stack):
        // 1. Native Top-Screen lined rainbow parchment + outer corner vines/wings/wave +
        //    1:1 Speech-Bubble Save Summary in the upper half.
        vec3 col = sample_top(uv, duv);

        // 2. Superimpose KIU's 3 leather-bound Tomes (`I / II / III`), connected speech-bubble
        //    pointer tail (`p.y >= 114.0`, emerging from the black Speech Bubble below text),
        //    `Back`, `How to Play`, and sub-prompts keyed analytically from `#00FFFF` (`0, 1, 1`).
        vec3 ref_bg = sample_bot_fast(vec2(4.0 / W, 4.0 / H));
        float ref_cyan = min(ref_bg.g, ref_bg.b) - ref_bg.r;
        if (ref_cyan > 0.05 && p.y >= 114.0) {
            vec3 b_col = sample_bot(uv, duv);
            vec3 c_norm = clamp((b_col - ref_bg) / ref_cyan + vec3(0.0, 1.0, 1.0), 0.0, 1.0);
            float bg_amt = clamp(
                min(c_norm.g, c_norm.b) - c_norm.r - 1.2 * abs(c_norm.g - c_norm.b),
                0.0,
                1.0
            );
            float fg_a = (1.0 - bg_amt) * clamp(ref_cyan, 0.0, 1.0);
            vec3 premul_fg = clamp(c_norm - bg_amt * vec3(0.0, 1.0, 1.0), 0.0, 1.0) * clamp(ref_cyan, 0.0, 1.0);
            col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
        }
        colour = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
    }

    if (crop.layout_kind == 3) {
        // WeaponSelect (Gear Hub, Weapon Category Select, Weapon List, & Power Configurator):
        vec3 col = sample_top(uv, duv);
        float bot_x0 = crop.pad0;
        bool is_power = crop.pad1 < 0.0;
        bool is_list = crop.pad1 > 0.0 && crop.pad1 < 0.775;
        float bot_s = max(abs(crop.pad1), 0.01);
        float bot_w = 320.0 * bot_s;
        float bot_h = 240.0 * bot_s;
        float bot_y0 = 240.0 - bot_h;
        vec3 ref_bg = sample_bot_fast(vec2(318.5 / 320.0, 238.5 / 240.0));
        float ref_mag = min(ref_bg.r, ref_bg.b) - ref_bg.g;
        const vec2 probes[3] = vec2[3](
            vec2(318.5 / 320.0, 2.0 / 240.0),
            vec2(72.0 / 320.0, 234.0 / 240.0),
            vec2(1.5 / 320.0, 2.0 / 240.0)
        );
        for (int i = 0; i < 3; i++) {
            vec3 cand = sample_bot_fast(probes[i]);
            float m = min(cand.r, cand.b) - cand.g;
            if (m > ref_mag) {
                ref_bg = cand;
                ref_mag = m;
            }
        }
        if (ref_mag > 0.04 && p.x >= bot_x0 && p.x <= bot_x0 + bot_w && p.y >= bot_y0 && p.y <= bot_y0 + bot_h) {
            vec2 local_uv = (p - vec2(bot_x0, bot_y0)) / vec2(bot_w, bot_h);
            vec2 local_duv = dp / vec2(bot_w, bot_h);
            vec3 b_col = sample_bot(local_uv, local_duv);
            vec3 c_norm = clamp((b_col - ref_bg) / ref_mag + vec3(1.0, 0.0, 1.0), 0.0, 1.0);
            vec2 bp = local_uv * vec2(320.0, 240.0);
            bool in_opaque_well = (is_power && (
                (bp.x >= 1.0 && bp.x <= 148.0 && bp.y >= 50.0 && bp.y <= 200.0) ||
                (bp.x >= 147.0 && bp.x <= 307.0 && bp.y >= 26.0 && bp.y <= 200.0)
            )) || (is_list && bp.x >= 3.5 && bp.x <= 314.5 && bp.y >= 31.0 && bp.y <= 192.0);
            float raw_mag = min(c_norm.r, c_norm.b) - c_norm.g - 3.2 * abs(c_norm.r - c_norm.b);
            float bg_amt = in_opaque_well
                ? smoothstep(0.90, 0.97, raw_mag)
                : clamp((raw_mag - 0.03) / 0.97, 0.0, 1.0);
            float fg_a = 1.0 - bg_amt;
            vec3 premul_fg = clamp(b_col - bg_amt * ref_bg, 0.0, 1.0);
            col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
        }
        colour = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
    }

    if (crop.layout_kind == 4) {
        // Pause (In-Battle Pause Menu, Training Mode Pause, Options/Controls/Sound, Quit Modal, & Photo Mode):
        //   pad0 = PauseMenu state:
        //     1, 2, 3, 4 -> Full uncropped 320x240 bottom screen centered (256x192, exact 4:3) with gilded border
        //     5, 6, 7    -> Options / Controls / Volume (full uncropped 320x240 centered above 54px bottom help bar)
        //     9          -> Remove Display / Photo Mode (clean 16:9 view + bottom-right DISPLAY tab only)
        //     10+        -> Hidden via H key (clean 16:9 top screen only)
        vec3 col = sample_top(uv, duv);

        if (crop.pad0 >= 9.5) {
            colour = vec4(clamp(col, 0.0, 1.0), 1.0);
            return;
        }

        bool is_photo = crop.pad0 >= 8.5;
        bool is_options = !is_photo && crop.pad0 >= 4.5;

        if (is_photo) {
            // Clean 16:9 screenshot view: show only KIU's bottom-right `DISPLAY` tab
            // (`bx = 222..320, by = 207..240` = 98x33) anchored cleanly at bottom-right.
            vec2 tab_min = vec2(W - 88.0, H - 30.0);
            vec2 tab_max = vec2(W, H);
            if (p.x >= tab_min.x && p.x <= tab_max.x && p.y >= tab_min.y && p.y <= tab_max.y) {
                vec2 local = (p - tab_min) / (tab_max - tab_min);
                vec2 buv = vec2(mix(222.0 / 320.0, 1.0, local.x), mix(207.0 / 240.0, 1.0, local.y));
                vec2 bduv = dp / (tab_max - tab_min) * vec2(98.0 / 320.0, 33.0 / 240.0);
                col = sample_bot(buv, bduv);
            }
            colour = vec4(clamp(col, 0.0, 1.0), 1.0);
            return;
        }

        // Composite the FULL uncropped 320x240 bottom screen (exact 4:3) so Training Mode's
        // exit arrow and all edge buttons are always completely visible and clickable.
        vec2 card_size = is_options ? vec2(224.0, 168.0) : vec2(256.0, 192.0);
        float card_y0 = is_options ? 10.0 : (H - 192.0) * 0.5;
        vec2 card_min = vec2((W - card_size.x) * 0.5, card_y0);
        vec2 card_max = card_min + card_size;
        float radius = 4.0;

        // Signed distance to the rounded screen rectangle (`<= 0` inside the 320x240 screen).
        vec2 card_center = 0.5 * (card_min + card_max);
        vec2 card_half = 0.5 * card_size;
        vec2 q = abs(p - card_center) - (card_half - vec2(radius));
        float dist = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - radius;

        // Soft drop shadow behind the bordered frame (offset +3px downward).
        vec2 qs = abs((p - vec2(0.0, 3.0)) - card_center) - (card_half - vec2(radius));
        float sdist = length(max(qs, vec2(0.0))) + min(max(qs.x, qs.y), 0.0) - radius - 3.0;
        if (sdist > 0.0 && sdist < 12.0) {
            float shadow = (1.0 - smoothstep(0.0, 12.0, sdist)) * 0.62;
            col *= (1.0 - shadow);
        }

        // Layered Kid Icarus frame wrapped outside `dist <= 0`:
        // dark outer ink rim -> gilded warm-gold metallic border -> dark inner bezel -> full 320x240 screen.
        float aa = max(dp.x, dp.y) * 0.75;
        float rim_mask = 1.0 - smoothstep(3.0 - aa, 3.0 + aa, dist);
        if (rim_mask > 0.0) {
            col = mix(col, vec3(0.09, 0.06, 0.05), rim_mask * 0.94);
        }
        float gold_mask = 1.0 - smoothstep(2.1 - aa, 2.1 + aa, dist);
        if (gold_mask > 0.0) {
            float sheen = clamp((p.y - card_min.y) / card_size.y, 0.0, 1.0);
            vec3 gold_col = mix(vec3(0.96, 0.86, 0.54), vec3(0.74, 0.58, 0.25), sheen);
            col = mix(col, gold_col, gold_mask);
        }
        float inset_mask = 1.0 - smoothstep(0.65 - aa, 0.65 + aa, dist);
        if (inset_mask > 0.0) {
            col = mix(col, vec3(0.11, 0.08, 0.06), inset_mask);
        }
        float card_mask = 1.0 - smoothstep(-aa, aa, dist);
        if (card_mask > 0.0) {
            vec2 buv = clamp((p - card_min) / card_size, vec2(0.0), vec2(1.0));
            vec2 bduv = dp / card_size;
            vec3 card_col = sample_bot(buv, bduv);
            col = mix(col, card_col, card_mask);
        }

        colour = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
    }

    if (crop.layout_kind == 6) {
        // Together / Multiplayer Unified 16:9 Presenter (`pad0` = sub 0..=10, `pad1` = flags):
        //   flags bit 0 (`1`): hide team strips in Live Match HUD (`sub == 10`)
        //   flags bit 1 (`2`): guest `Dialog::UpdateInput` modal active (`sub <= 6`)
        int sub = int(crop.pad0 + 0.5);
        int tflags = int(crop.pad1 + 0.5);
        bool bot_black = together_bot_is_black();
        if (bot_black) {
            colour = vec4(clamp(sample_top(uv, duv), 0.0, 1.0), 1.0);
            return;
        }
        bool modal = (sub <= 6) && (((tflags & 2) != 0) || together_bot_is_modal());
        vec3 col = vec3(0.0);

        if (sub == 0) {
            // 0. Together Root (Option A — Split Stage + Auto Battle Stats):
            vec3 bs_probe = sample_top_fast(vec2(200.0 / 400.0, 30.0 / 240.0));
            bool show_stats = (bs_probe.r < 0.88 && bs_probe.b < 0.68);
            col = together_parchment_bg(p, dp, W, !show_stats);
            if (show_stats) {
                comp_card(
                    col, p, dp,
                    vec2(13.0, 49.0), vec2(218.0, 162.0),
                    vec2(5.0, 21.0), vec2(395.0, 199.0),
                    false, 8.0, vec4(0.18, 0.10, 0.04, 1.0), 1.4, 0.42
                );
            } else {
                comp_keyed(col, p, dp, vec2(19.0, 12.0), vec2(183.0, 106.0), vec2(18.0, 17.0), vec2(182.0, 111.0), false, 1);
                comp_keyed(col, p, dp, vec2(48.0, 75.0), vec2(206.0, 197.0), vec2(137.0, 48.0), vec2(340.0, 205.0), false, 4);
                comp_keyed(col, p, dp, vec2(158.0, 4.0), vec2(290.0, 29.0), vec2(225.0, 1.0), vec2(357.0, 26.0), false, 1);
            }
            comp_card(
                col, p, dp,
                vec2(301.0, 0.0), vec2(W, 21.0),
                vec2(146.0, 0.0), vec2(320.0, 29.0),
                true, 5.0, vec4(0.05, 0.05, 0.05, 1.0), 0.6, 0.25
            );
            if (!modal) {
                comp_keyed(col, p, dp, vec2(219.0, 45.0), vec2(406.0, 97.0), vec2(3.0, 29.0), vec2(305.0, 113.0), true, 0);
                comp_keyed(col, p, dp, vec2(235.0, 105.0), vec2(406.0, 147.0), vec2(37.0, 113.0), vec2(312.0, 180.0), true, 0);
                comp_keyed(col, p, dp, vec2(304.0, 155.0), vec2(396.0, 192.0), vec2(178.0, 183.0), vec2(318.0, 239.0), true, 0);
                comp_keyed(col, p, dp, vec2(7.0, 174.0), vec2(42.0, 203.0), vec2(0.0, 195.0), vec2(55.0, 240.0), true, 0);
            }
        } else if (sub == 1) {
            // 1. Nearby Connection List (Option A — Asymmetric Sanctuary Theater):
            col = together_sanctuary_bg(p, dp, W);
            if (!modal) {
                comp_card(
                    col, p, dp,
                    vec2(208.0, 46.0), vec2(418.0, 174.0),
                    vec2(0.0, 0.0), vec2(320.0, 195.0),
                    true, 6.5, vec4(0.55, 0.82, 1.0, 0.90), 1.2, 0.55
                );
                comp_keyed(col, p, dp, vec2(7.0, 186.0), vec2(42.0, 212.0), vec2(0.0, 198.0), vec2(55.0, 240.0), true, 0);
                comp_keyed(col, p, dp, vec2(395.0, 178.0), vec2(417.0, 204.0), vec2(280.0, 198.0), vec2(320.0, 240.0), true, 0);
            }
        } else if (sub == 2) {
            // 2. Nearby Mode Select (Option B — Full-Width Widescreen Key-Art Hero):
            col = together_parchment_bg(p, dp, W, false);
            comp_keyed(col, p, dp, vec2(17.0, 1.0), vec2(183.0, 49.0), vec2(17.0, 6.0), vec2(183.0, 54.0), false, 1);
            comp_card(
                col, p, dp,
                vec2(21.0, 46.0), vec2(406.0, 138.0),
                vec2(10.0, 54.0), vec2(380.0, 196.0),
                false, 5.0, vec4(0.14, 0.07, 0.04, 1.0), 1.4, 0.45
            );
            if (!modal) {
                comp_keyed(col, p, dp, vec2(62.0, 141.0), vec2(222.0, 207.0), vec2(3.0, 0.0), vec2(317.0, 130.0), true, 0);
                // Exclude bottom-left Back arrow from the right Free-for-All emblem slot
                if (!(p.x >= 242.0 && p.x <= 272.0 && p.y >= 179.0 && p.y <= 205.0)) {
                    comp_keyed(col, p, dp, vec2(242.0, 145.0), vec2(402.0, 205.0), vec2(3.0, 130.0), vec2(317.0, 235.0), true, 0);
                }
                comp_keyed(col, p, dp, vec2(7.0, 174.0), vec2(42.0, 203.0), vec2(0.0, 195.0), vec2(55.0, 240.0), true, 0);
            }
        } else if (sub == 3) {
            // 3. Host / Joiner Match Lobby (Option A — Unified Console Dashboard):
            col = together_lobby_bg(p);
            if (p.y < 27.3) {
                col = vec3(0.03, 0.03, 0.05);
                comp_card(col, p, dp, vec2(3.0, 5.0), vec2(20.0, 22.0), vec2(0.0, 0.0), vec2(17.0, 17.0), false, 0.0, vec4(0.0), 0.0, 0.0);
                comp_card(col, p, dp, vec2(22.0, 0.7), vec2(214.0, 26.7), vec2(36.0, 0.0), vec2(363.0, 45.0), false, 0.0, vec4(0.0), 0.0, 0.0);
                if (!modal) {
                    comp_card(col, p, dp, vec2(221.0, 4.3), vec2(422.0, 23.0), vec2(0.0, 0.0), vec2(320.0, 29.0), true, 2.0, vec4(0.0), 0.0, 0.0);
                }
            } else if (p.y >= 222.7) {
                col = vec3(0.0);
                if (p.x >= 97.0 && p.x <= 330.0) {
                    vec2 suv = vec2(mix(67.0 / 400.0, 333.0 / 400.0, (p.x - 97.0) / 233.0), mix(218.0 / 240.0, 237.0 / 240.0, (p.y - 222.7) / 17.3));
                    col = sample_top(suv, dp / vec2(400.0, 240.0));
                }
            } else {
                comp_card(col, p, dp, vec2(8.0, 35.0), vec2(59.0, 53.0), vec2(1.0, 189.0), vec2(61.0, 210.0), false, 4.5, vec4(0.70, 0.68, 0.65, 0.9), 0.8, 0.30);
                comp_card(col, p, dp, vec2(67.0, 32.0), vec2(360.0, 130.0), vec2(4.0, 46.0), vec2(395.0, 177.0), false, 5.5, vec4(0.43, 0.39, 0.36, 0.9), 0.9, 0.34);
                comp_card(col, p, dp, vec2(100.0, 133.0), vec2(327.0, 156.0), vec2(82.0, 180.0), vec2(388.0, 212.0), false, 4.0, vec4(0.43, 0.39, 0.36, 0.85), 0.8, 0.30);
                if (!modal) {
                    comp_card(col, p, dp, vec2(8.0, 160.0), vec2(200.0, 220.0), vec2(0.0, 69.0), vec2(320.0, 169.0), true, 5.5, vec4(0.16, 0.11, 0.09, 1.0), 1.2, 0.42);
                    vec2 ae_min = vec2(208.0, 167.0);
                    vec2 ae_max = vec2(259.0, 215.0);
                    if (p.x >= ae_min.x && p.x <= ae_max.x && p.y >= ae_min.y && p.y <= ae_max.y) {
                        vec2 local = (p - ae_min) / (ae_max - ae_min);
                        float d_circ = length((local - vec2(0.5, 0.48)) * vec2(1.0, 1.04));
                        bool in_label = (local.y >= 0.70 && local.y <= 0.96);
                        if (d_circ <= 0.48 || in_label) {
                            vec2 buv = mix(vec2(11.0 / 320.0, 168.0 / 240.0), vec2(87.0 / 320.0, 239.0 / 240.0), local);
                            col = sample_bot(buv, dp / (ae_max - ae_min) * vec2(76.0 / 320.0, 71.0 / 240.0));
                        }
                    }
                    comp_keyed(col, p, dp, vec2(266.0, 169.0), vec2(419.0, 214.0), vec2(102.0, 177.0), vec2(318.0, 237.0), true, 2);
                }
            }
        } else if (sub == 4) {
            // 4. Standalone Together -> Gear Sets:
            col = together_lobby_bg(p);
            if (p.y >= 218.0) {
                col = vec3(0.0);
                if (p.x >= 80.0 && p.x <= 346.66666) {
                    vec2 suv = vec2((66.66666 + (p.x - 80.0)) / 400.0, mix(217.0 / 240.0, 237.0 / 240.0, (p.y - 218.0) / 22.0));
                    col = sample_top(suv, dp / vec2(400.0, 240.0));
                }
            } else {
                comp_card(col, p, dp, vec2(12.0, 40.0), vec2(252.0, 123.0), vec2(3.0, 24.0), vec2(395.0, 160.0), false, 6.0, vec4(0.43, 0.39, 0.36, 0.9), 0.9, 0.36);
                comp_card(col, p, dp, vec2(32.0, 131.0), vec2(232.0, 153.0), vec2(47.0, 165.0), vec2(352.0, 198.0), false, 4.0, vec4(0.43, 0.39, 0.36, 0.85), 0.8, 0.32);
                if (!modal) {
                    comp_card(col, p, dp, vec2(259.0, 40.0), vec2(417.0, 172.0), vec2(40.0, 3.0), vec2(317.0, 233.0), true, 6.0, vec4(0.16, 0.11, 0.09, 0.92), 1.2, 0.44);
                    comp_card(col, p, dp, vec2(9.0, 183.0), vec2(45.0, 210.0), vec2(2.0, 196.0), vec2(59.0, 239.0), true, 6.0, vec4(1.0, 1.0, 1.0, 0.75), 0.8, 0.35);
                }
            }
        } else if (sub == 5) {
            // 5. Lobby PLAYERS Roster:
            col = together_sanctuary_bg(p, dp, W);
            if (!modal) {
                comp_card(
                    col, p, dp,
                    vec2(208.0, 46.0), vec2(419.0, 179.0),
                    vec2(0.0, 4.0), vec2(320.0, 205.0),
                    true, 6.0, vec4(0.65, 0.84, 1.0, 0.92), 1.2, 0.56
                );
                comp_card(
                    col, p, dp,
                    vec2(345.0, 184.0), vec2(419.0, 206.0),
                    vec2(218.0, 209.0), vec2(320.0, 240.0),
                    true, 5.0, vec4(1.0, 1.0, 1.0, 0.85), 0.9, 0.45
                );
                comp_keyed(col, p, dp, vec2(7.0, 160.0), vec2(39.0, 183.0), vec2(0.0, 207.0), vec2(48.0, 240.0), true, 7);
            }
        } else if (sub == 6) {
            // 6. Lobby RULES & Stage Select:
            col = together_parchment_bg(p, dp, W, false);
            comp_keyed(col, p, dp, vec2(17.0, 5.0), vec2(183.0, 91.0), vec2(17.0, 7.0), vec2(183.0, 93.0), false, 1);
            comp_card(
                col, p, dp,
                vec2(12.0, 102.0), vec2(205.0, 157.0),
                vec2(48.0, 97.0), vec2(363.0, 186.0),
                false, 6.0, vec4(0.37, 0.24, 0.13, 0.78), 1.0, 0.42
            );
            comp_card(col, p, dp, vec2(48.0, 180.0), vec2(94.0, 196.0), vec2(0.0, 186.0), vec2(62.0, 207.0), false, 4.0, vec4(0.55, 0.47, 0.37, 0.88), 0.8, 0.32);
            if (!modal) {
                comp_card(
                    col, p, dp,
                    vec2(211.0, 21.0), vec2(418.0, 151.0),
                    vec2(13.0, 0.0), vec2(307.0, 185.0),
                    true, 6.0, vec4(0.24, 0.14, 0.07, 0.95), 1.2, 0.46
                );
                comp_keyed(col, p, dp, vec2(299.0, 164.0), vec2(418.0, 195.0), vec2(143.0, 193.0), vec2(319.0, 239.0), true, 0);
                comp_keyed(col, p, dp, vec2(7.0, 175.0), vec2(42.0, 202.0), vec2(0.0, 200.0), vec2(52.0, 240.0), true, 0);
            }
        } else if (sub == 7) {
            // 7. Practice Range (Waiting Room):
            if (p.y < 25.3) {
                col = vec3(0.03, 0.04, 0.06);
                comp_card(col, p, dp, vec2(3.0, 4.0), vec2(20.0, 21.0), vec2(0.0, 0.0), vec2(17.0, 17.0), false, 0.0, vec4(0.0), 0.0, 0.0);
                comp_card(col, p, dp, vec2(21.0, 0.7), vec2(208.0, 24.7), vec2(36.0, 0.0), vec2(363.0, 43.0), false, 0.0, vec4(0.0), 0.0, 0.0);
                comp_card(col, p, dp, vec2(300.0, 3.3), vec2(420.0, 22.0), vec2(37.0, 0.0), vec2(222.0, 29.0), true, 4.5, vec4(1.0, 1.0, 1.0, 0.72), 0.8, 0.0);
            } else {
                vec2 suv = vec2(p.x / W, mix(43.0 / 240.0, 1.0, (p.y - 25.3) / (240.0 - 25.3)));
                col = sample_top(suv, dp / vec2(W, 240.0));
                comp_glass_box(col, p, dp, vec2(329.0, 31.0), vec2(419.0, 56.0), 4.5, vec4(0.07, 0.09, 0.13, 0.70), vec4(0.63, 0.82, 1.0, 0.68), 0.8);
                comp_card(col, p, dp, vec2(331.5, 36.5), vec2(341.5, 49.5), vec2(8.0, 35.0), vec2(38.0, 73.0), true, 1.5, vec4(0.0), 0.0, 0.0);
                comp_keyed(col, p, dp, vec2(343.0, 34.0), vec2(406.0, 52.5), vec2(96.0, 77.0), vec2(237.0, 118.0), true, 5);
                comp_keyed(col, p, dp, vec2(135.0, 196.0), vec2(205.0, 238.0), vec2(38.0, 178.0), vec2(135.0, 239.0), true, 3);
            }
        } else if (sub == 8) {
            // 8. Post-Match Victory Podium:
            col = sample_top(uv, duv);
            comp_card(
                col, p, dp,
                vec2(239.0, 65.0), vec2(417.0, 165.0),
                vec2(0.0, 3.0), vec2(320.0, 180.0),
                true, 6.5, vec4(1.0, 0.84, 0.43, 0.95), 1.4, 0.62
            );
        } else if (sub == 9) {
            // 9. Post-Match Mystery Bonus:
            if (p.x < 18.0) {
                col = sample_top(vec2(p.x / 400.0, uv.y), dp / vec2(400.0, 240.0));
            } else if (p.x > W - 18.0) {
                float tx = 382.0 + (p.x - (W - 18.0));
                col = sample_top(vec2(tx / 400.0, uv.y), dp / vec2(400.0, 240.0));
            } else {
                float tx = mix(17.0, 383.0, (p.x - 18.0) / (W - 36.0));
                col = sample_top(vec2(tx / 400.0, uv.y), dp / vec2(W, 240.0));
            }
            comp_card(
                col, p, dp,
                vec2(259.0, 52.0), vec2(405.0, 81.0),
                vec2(5.0, 21.0), vec2(317.0, 83.0),
                true, 5.0, vec4(0.73, 0.43, 0.0, 1.0), 1.1, 0.50
            );
            comp_card(
                col, p, dp,
                vec2(272.0, 91.0), vec2(392.0, 147.0),
                vec2(4.0, 122.0), vec2(187.0, 208.0),
                true, 5.0, vec4(1.0, 0.88, 0.57, 0.90), 1.1, 0.50
            );
        } else {
            // 10. Live Multiplayer Combat HUD:
            col = sample_top(uv, duv);
            bool hide_teams = (tflags & 1) != 0;
            comp_glass_box(col, p, dp, vec2(164.0, 4.0), vec2(263.0, 33.0), 5.0, vec4(0.05, 0.06, 0.09, 0.72), vec4(1.0, 1.0, 1.0, 0.65), 0.8);
            comp_keyed(col, p, dp, vec2(176.5, 6.0), vec2(250.0, 19.3), vec2(107.0, 5.0), vec2(217.0, 25.0), true, 6);
            comp_card(col, p, dp, vec2(194.5, 19.3), vec2(232.0, 31.3), vec2(135.0, 25.0), vec2(187.0, 43.0), true, 3.0, vec4(0.0), 0.0, 0.0);
            if (!hide_teams) {
                comp_glass_box(col, p, dp, vec2(5.0, 44.0), vec2(73.0, 108.0), 4.5, vec4(0.04, 0.05, 0.07, 0.48), vec4(1.0, 1.0, 1.0, 0.38), 0.5);
                comp_keyed(col, p, dp, vec2(7.5, 46.5), vec2(70.5, 106.0), vec2(0.0, 60.0), vec2(103.0, 157.0), true, 3);
                comp_glass_box(col, p, dp, vec2(353.0, 44.0), vec2(421.0, 108.0), 4.5, vec4(0.04, 0.05, 0.07, 0.48), vec4(0.78, 0.67, 1.0, 0.38), 0.5);
                comp_keyed(col, p, dp, vec2(355.5, 46.5), vec2(418.5, 106.0), vec2(217.0, 60.0), vec2(320.0, 157.0), true, 3);
            }
            comp_card(
                col, p, dp,
                vec2(350.0, 203.0), vec2(420.0, 235.0),
                vec2(45.0, 198.0), vec2(137.0, 240.0),
                true, 4.5, vec4(1.0, 1.0, 1.0, 0.78), 0.8, 0.50
            );
        }

        if (modal) {
            comp_centered_modal(col, p, dp, W, H);
        }
        colour = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
    }

    if (crop.layout_kind == 5) {
        // NewFileProfile (New File Profile Confirmation, Notice Dialogs, Name/Mii, & Birthday Entry):
        //   pad0 < 1.5 -> Chroma-keyed `#00FFFF` `YES / NO` pills on right + bottom-left `Back`
        //                 (blank pastel screens during Name/Mii entry key out cleanly to transparent).
        //   pad0 >= 1.5 -> Uncropped `320x240` Birthday Entry picker (`2`) or Notice dialog (`3`)
        //                  framed cleanly at exact 4:3 (`180x135`) at `(238, 37)` beside the Profile Card.
        vec3 col = sample_top(uv, duv);

        if (crop.pad0 < 1.5) {
            vec3 ref_bg = sample_bot_fast(vec2(4.0 / W, 4.0 / H));
            float ref_cyan = min(ref_bg.g, ref_bg.b) - ref_bg.r;
            if (ref_cyan > 0.05) {
                vec3 b_col = sample_bot(uv, duv);
                vec3 c_norm = clamp((b_col - ref_bg) / ref_cyan + vec3(0.0, 1.0, 1.0), 0.0, 1.0);
                float bg_amt = clamp(
                    min(c_norm.g, c_norm.b) - c_norm.r - 1.2 * abs(c_norm.g - c_norm.b),
                    0.0,
                    1.0
                );
                float fg_a = (1.0 - bg_amt) * clamp(ref_cyan, 0.0, 1.0);
                vec3 premul_fg = clamp(c_norm - bg_amt * vec3(0.0, 1.0, 1.0), 0.0, 1.0) * clamp(ref_cyan, 0.0, 1.0);
                col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
            }
            colour = vec4(clamp(col, 0.0, 1.0), 1.0);
            return;
        }

        vec2 card_min = vec2(238.0, 37.0);
        vec2 card_size = vec2(180.0, 135.0);
        vec2 card_max = card_min + card_size;
        float radius = 4.0;

        vec2 card_center = 0.5 * (card_min + card_max);
        vec2 card_half = 0.5 * card_size;
        vec2 q = abs(p - card_center) - (card_half - vec2(radius));
        float dist = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - radius;

        // Fade border/shadow smoothly to zero during full-screen black transitions.
        float fade = smoothstep(0.02, 0.14, max3(sample_bot_fast(vec2(0.5, 0.5))));

        vec2 qs = abs((p - vec2(0.0, 2.5)) - card_center) - (card_half - vec2(radius));
        float sdist = length(max(qs, vec2(0.0))) + min(max(qs.x, qs.y), 0.0) - radius - 2.5;
        if (sdist > 0.0 && sdist < 10.0) {
            float shadow = (1.0 - smoothstep(0.0, 10.0, sdist)) * 0.45 * fade;
            col *= (1.0 - shadow);
        }

        float aa = max(dp.x, dp.y) * 0.75;
        float rim_mask = (1.0 - smoothstep(2.6 - aa, 2.6 + aa, dist)) * fade;
        if (rim_mask > 0.0) {
            col = mix(col, vec3(0.10, 0.07, 0.06), rim_mask * 0.92);
        }
        float gold_mask = (1.0 - smoothstep(1.8 - aa, 1.8 + aa, dist)) * fade;
        if (gold_mask > 0.0) {
            float sheen = clamp((p.y - card_min.y) / card_size.y, 0.0, 1.0);
            vec3 gold_col = mix(vec3(0.95, 0.85, 0.54), vec3(0.75, 0.60, 0.28), sheen);
            col = mix(col, gold_col, gold_mask);
        }
        float inset_mask = (1.0 - smoothstep(0.55 - aa, 0.55 + aa, dist)) * fade;
        if (inset_mask > 0.0) {
            col = mix(col, vec3(0.14, 0.10, 0.08), inset_mask);
        }
        float card_mask = 1.0 - smoothstep(-aa, aa, dist);
        if (card_mask > 0.0) {
            vec2 local = clamp((p - card_min) / card_size, vec2(0.0), vec2(1.0));
            vec2 buv = (crop.pad0 >= 2.5)
                ? vec2(mix(16.0 / 320.0, 304.0 / 320.0, local.x), mix(18.0 / 240.0, 222.0 / 240.0, local.y))
                : local;
            vec2 bduv = (crop.pad0 >= 2.5)
                ? (dp / card_size) * vec2(288.0 / 320.0, 204.0 / 240.0)
                : (dp / card_size);
            vec3 card_col = sample_bot(buv, bduv);
            col = mix(col, card_col, card_mask);
        }

        colour = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
    }

    // SoloHub (Option B — Perimeter Sanctuary Frame):
    // 1. Live 3D Sanctuary camera + relocated top-left Total Hearts + bottom-center blurb
    vec3 col = sample_top(uv, duv);

    // 2. Repurposed 1:1 bottom-screen station sprites keyed cleanly from `#FF00FF`,
    //    normalized against the top-center reference pixel so full-screen black/white
    //    transitions fade seamlessly with zero tint.
    vec3 ref_bg = sample_bot_fast(vec2(0.5, 8.0 / H));
    float ref_mag = min(ref_bg.r, ref_bg.b) - ref_bg.g;
    if (ref_mag > 0.05) {
        vec3 b_col = sample_bot(uv, duv);
        vec3 c_norm = clamp((b_col - ref_bg) / ref_mag + vec3(1.0, 0.0, 1.0), 0.0, 1.0);
        float bg_amt = clamp(
            min(c_norm.r, c_norm.b) - c_norm.g - 1.2 * abs(c_norm.r - c_norm.b),
            0.0,
            1.0
        );
        float fg_a = (1.0 - bg_amt) * clamp(ref_mag, 0.0, 1.0);
        vec3 premul_fg = clamp(c_norm - bg_amt * vec3(1.0, 0.0, 1.0), 0.0, 1.0) * clamp(ref_mag, 0.0, 1.0);
        col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
    }

    colour = vec4(clamp(col, 0.0, 1.0), 1.0);
}
