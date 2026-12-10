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
        //   flags bit 1 (`2`): guest `Dialog::UpdateInput` or GPU modal dimmer active (`sub <= 6`)
        //   flags bit 2 (`4`): Lobby or Gear Sets `WEAPONS`/`POWERS` drawer open (`sub ∈ {3, 4}`)
        int sub = int(crop.pad0 + 0.5);
        int tflags = int(crop.pad1 + 0.5);
        bool bot_black = together_bot_is_black();
        if (bot_black) {
            colour = vec4(clamp(sample_top(uv, duv), 0.0, 1.0), 1.0);
            return;
        }
        if (sub == 0 || sub == 2 || sub == 3 || sub == 4 || sub == 6 || sub == 11) {
            // Native PICA 16:9 Together screens (`0` Root, `2` Mode Select, `3` Match Lobby,
            // `4` Gear Sets, `6` Lobby Rules, `11` Final Standings + EXIT / BATTLE AGAIN):
            // top screen keeps native lined parchment / gold borders, flourishes, and 1:1
            // repositioned widgets; bottom screen is cleared to pure `#0000FF` with all
            // controls and centered modals placed at exact 1:1 coordinates.
            vec3 col = sample_top(uv, duv);
            vec3 ref_bg = sample_bot_fast(vec2(4.0 / W, 4.0 / H));
            float ref_blue = ref_bg.b - max(ref_bg.r, ref_bg.g);
            const vec2 probes[3] = vec2[3](
                vec2(422.0 / W, 236.0 / H),
                vec2(4.0 / W, 236.0 / H),
                vec2(422.0 / W, 4.0 / H)
            );
            for (int i = 0; i < 3; i++) {
                vec3 cand = sample_bot_fast(probes[i]);
                float b = cand.b - max(cand.r, cand.g);
                if (b > ref_blue) {
                    ref_bg = cand;
                    ref_blue = b;
                }
            }
            bool native_modal = (tflags & 2) != 0;
            bool together_drawer = (sub == 3 || sub == 4) && ((tflags & 4) != 0);
            if (native_modal) {
                col *= 0.48;
            }
            if (ref_blue > 0.05) {
                vec3 b_col = sample_bot(uv, duv);
                vec3 c_norm = clamp((b_col - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
                // Protect deep-blue weapon icons strictly inside the opaque card faces,
                // AUTOEQUIP disk, open drawer interior, cyan RULES tab center, and Final
                // Standings rows — inset from every rounded outer edge so every floating
                // card gets exact subpixel anti-aliasing with zero blue fringe.
                bool in_opaque_well =
                    (!native_modal && sub == 3 && !together_drawer && (
                        (p.x >= 295.5 && p.x <= 349.4 && p.y >= 3.4 && p.y <= 16.0) ||
                        (length(p - vec2(141.9, 193.4)) < 13.5) ||
                        (p.x >= 188.9 && p.x <= 237.8 && p.y >= 125.0 && p.y <= 163.5) ||
                        (p.x >= 148.3 && p.x <= 278.3 && p.y >= 127.6 && p.y <= 160.9) ||
                        (p.x >= 126.0 && p.x <= 300.7 && p.y >= 134.9 && p.y <= 153.6)
                    )) ||
                    (!native_modal && sub == 3 && together_drawer && (
                        (p.x >= 190.5 && p.x <= 236.1 && p.y >= 128.9 && p.y <= 212.3) ||
                        (p.x >= 159.6 && p.x <= 267.1 && p.y >= 153.0 && p.y <= 180.5) ||
                        (p.x >= 141.1 && p.x <= 285.6 && p.y >= 159.0 && p.y <= 174.5)
                    )) ||
                    (!native_modal && sub == 4 && !together_drawer && (
                        (p.x >= 175.7 && p.x <= 250.9 && p.y >= 131.0 && p.y <= 190.2) ||
                        (p.x >= 113.3 && p.x <= 313.3 && p.y >= 135.0 && p.y <= 186.2) ||
                        (p.x >= 78.9 && p.x <= 347.7 && p.y >= 146.2 && p.y <= 175.0)
                    )) ||
                    (!native_modal && sub == 4 && together_drawer && (
                        (p.x >= 188.4 && p.x <= 238.2 && p.y >= 120.9 && p.y <= 212.1) ||
                        (p.x >= 154.6 && p.x <= 272.1 && p.y >= 147.2 && p.y <= 177.3) ||
                        (p.x >= 134.4 && p.x <= 292.3 && p.y >= 153.8 && p.y <= 170.7)
                    )) ||
                    (!native_modal && sub == 11 && (
                        p.x >= 225.5 && p.x <= 411.0 && p.y >= 41.0 && p.y <= 159.5
                    ));
                float pure_blue = c_norm.b - max(c_norm.r, c_norm.g);
                float bg_amt = in_opaque_well
                    ? smoothstep(0.88, 0.96, pure_blue)
                    : clamp(pure_blue, 0.0, 1.0);
                float fg_a = (1.0 - bg_amt) * clamp(ref_blue, 0.0, 1.0);
                vec3 premul_fg = clamp(c_norm - bg_amt * vec3(0.0, 0.0, 1.0), 0.0, 1.0) * clamp(ref_blue, 0.0, 1.0);
                col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
            } else if (native_modal) {
                comp_centered_modal(col, p, dp, W, H);
            }
            colour = vec4(clamp(col, 0.0, 1.0), 1.0);
            return;
        }
        bool modal = (sub <= 6) && (((tflags & 2) != 0) || together_bot_is_modal());
        vec3 col = vec3(0.0);

        if (sub == 1) {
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
                // Bottom-right control strip (`y=209..240`): LvsD draws `LIGHT/DARK` (`x=218..320`),
                // FFA with Custom Handicap draws the wider `HANDICAP` bar (`x=124..320`), and standard
                // FFA leaves this strip bare parchment (omit card cleanly when empty).
                vec3 ref_p = sample_bot_fast(vec2(72.0 / 320.0, 224.0 / 240.0));
                bool has_handicap =
                    length(sample_bot_fast(vec2(150.0 / 320.0, 224.0 / 240.0)) - ref_p) > 0.12
                    || length(sample_bot_fast(vec2(190.0 / 320.0, 224.0 / 240.0)) - ref_p) > 0.12;
                bool has_team = !has_handicap && (
                    length(sample_bot_fast(vec2(236.0 / 320.0, 224.0 / 240.0)) - ref_p) > 0.12
                    || length(sample_bot_fast(vec2(269.0 / 320.0, 224.0 / 240.0)) - ref_p) > 0.12
                );
                if (has_handicap) {
                    comp_card(
                        col, p, dp,
                        vec2(276.8, 184.0), vec2(419.0, 206.0),
                        vec2(124.0, 209.0), vec2(320.0, 240.0),
                        true, 5.0, vec4(1.0, 1.0, 1.0, 0.85), 0.9, 0.45
                    );
                } else if (has_team) {
                    comp_card(
                        col, p, dp,
                        vec2(345.0, 184.0), vec2(419.0, 206.0),
                        vec2(218.0, 209.0), vec2(320.0, 240.0),
                        true, 5.0, vec4(1.0, 1.0, 1.0, 0.85), 0.9, 0.45
                    );
                }
                comp_keyed(col, p, dp, vec2(7.0, 160.0), vec2(39.0, 183.0), vec2(0.0, 207.0), vec2(48.0, 240.0), true, 7);
            }
        } else if (sub == 7) {
            // 7. Practice Range (Waiting Room):
            if (p.y < 25.3) {
                col = vec3(0.03, 0.04, 0.06);
                comp_card(col, p, dp, vec2(8.0, 0.7), vec2(201.0, 24.7), vec2(36.0, 0.0), vec2(368.0, 43.0), false, 0.0, vec4(0.0), 0.0, 0.0);
                // Show ONLY the `PLAYERS` tab (`[33..127, 0..29]`), omitting KIU's raw 3DS `OPTIONS` tab
                // and leaving the top-right corner unobstructed for the Multiplayer status badge.
                comp_card(col, p, dp, vec2(298.0, 3.3), vec2(359.0, 22.0), vec2(33.0, 0.0), vec2(127.0, 29.0), true, 4.5, vec4(1.0, 1.0, 1.0, 0.72), 0.8, 0.0);
            } else {
                vec2 suv = vec2(p.x / W, mix(43.0 / 240.0, 1.0, (p.y - 25.3) / (240.0 - 25.3)));
                col = sample_top(suv, dp / vec2(W, 240.0));
                comp_glass_box(col, p, dp, vec2(314.0, 31.0), vec2(421.0, 57.5), 4.5, vec4(0.07, 0.09, 0.13, 0.70), vec4(0.63, 0.82, 1.0, 0.68), 0.8);
                // Left ready slots (Light Team 0..2 or FFA 0..2), spinner + WAITING..., right ready slots (Dark Team 0..2),
                // plus keyed FFA rows 3..5 below left slots when present.
                comp_keyed(col, p, dp, vec2(317.0, 36.5), vec2(328.0, 51.5), vec2(7.0, 33.0), vec2(36.0, 72.0), true, 5);
                comp_keyed(col, p, dp, vec2(330.0, 34.0), vec2(405.0, 54.0), vec2(96.0, 74.0), vec2(237.0, 118.0), true, 5);
                comp_keyed(col, p, dp, vec2(407.0, 36.5), vec2(418.0, 51.5), vec2(284.0, 33.0), vec2(313.0, 72.0), true, 5);
                comp_keyed(col, p, dp, vec2(317.0, 58.5), vec2(328.0, 73.5), vec2(7.0, 72.0), vec2(36.0, 111.0), true, 5);
                // Full 3-slot Power Bar (`[0..136, 196..240]`, preserving Slot 0 on the left) centered cleanly
                // between the Practice Range damage counter and distance gauge.
                comp_keyed(col, p, dp, vec2(142.0, 206.0), vec2(242.0, 238.5), vec2(0.0, 196.0), vec2(136.0, 240.0), true, 3);
            }
        } else if (sub == 8) {
            // 8. Post-Match Victory Podium (Hearts Earned ONLY, chroma-keyed from `#0000FF`):
            //    Leaves the 3D victory podium & winner banner 100% unobstructed, floating ONLY
            //    the Acquired -> Arrow -> Current Hearts pills cleanly in the upper-right!
            col = sample_top(uv, duv);
            vec3 ref_bg = sample_bot_fast(vec2(160.0 / 320.0, 20.0 / 240.0));
            float ref_blue = ref_bg.b - max(ref_bg.r, ref_bg.g);
            const vec2 probes[2] = vec2[2](
                vec2(160.0 / 320.0, 210.0 / 240.0),
                vec2(8.0 / 320.0, 120.0 / 240.0)
            );
            for (int i = 0; i < 2; i++) {
                vec3 cand = sample_bot_fast(probes[i]);
                float b = cand.b - max(cand.r, cand.g);
                if (b > ref_blue) {
                    ref_bg = cand;
                    ref_blue = b;
                }
            }
            if (ref_blue > 0.05) {
                float vis = clamp(ref_blue, 0.0, 1.0);
                vec2 h_lo = vec2(266.0, 14.0);
                vec2 h_hi = vec2(418.0, 77.6);
                if (p.x >= h_lo.x && p.x <= h_hi.x && p.y >= h_lo.y && p.y <= h_hi.y) {
                    vec2 src_lo = vec2(18.0, 58.0);
                    vec2 src_hi = vec2(300.0, 176.0);
                    vec2 h_px = mix(src_lo, src_hi, (p - h_lo) / (h_hi - h_lo));
                    vec2 h_uv = h_px / vec2(320.0, 240.0);
                    vec2 h_duv = dp * ((src_hi - src_lo) / (h_hi - h_lo)) / vec2(320.0, 240.0);
                    vec3 bc = sample_bot(h_uv, h_duv);
                    vec3 cn = clamp((bc - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
                    float raw_b = clamp(cn.b - max(cn.r, cn.g), 0.0, 1.0);
                    // 0.08 floor keeps the slate-blue down arrow and pale ice-blue Current
                    // hearts pill (`raw_b ≈ 0.03`) 100% opaque while anti-aliasing edges cleanly.
                    float bg_amt = raw_b < 0.08 ? 0.0 : (raw_b - 0.08) / 0.92;
                    float fg_a = (1.0 - bg_amt) * vis;
                    vec3 premul_fg = clamp(cn - bg_amt * vec3(0.0, 0.0, 1.0), 0.0, 1.0) * vis;
                    col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
                }
            }
        } else if (sub == 9) {
            // 9. Post-Match Mystery Bonus (Weapon/Power/Idol description ONLY + optional
            //    TAKE / CONVERT TO HEARTS weapon-choice buttons, chroma-keyed from `#0000FF`):
            if (p.x < 18.0) {
                col = sample_top(vec2(p.x / 400.0, uv.y), dp / vec2(400.0, 240.0));
            } else if (p.x > W - 18.0) {
                float tx = 382.0 + (p.x - (W - 18.0));
                col = sample_top(vec2(tx / 400.0, uv.y), dp / vec2(400.0, 240.0));
            } else {
                float tx = mix(17.0, 383.0, (p.x - 18.0) / (W - 36.0));
                col = sample_top(vec2(tx / 400.0, uv.y), dp / vec2(W, 240.0));
            }
            vec3 ref_bg = sample_bot_fast(vec2(160.0 / 320.0, 108.0 / 240.0));
            float ref_blue = ref_bg.b - max(ref_bg.r, ref_bg.g);
            const vec2 probes[2] = vec2[2](
                vec2(160.0 / 320.0, 8.0 / 240.0),
                vec2(8.0 / 320.0, 120.0 / 240.0)
            );
            for (int i = 0; i < 2; i++) {
                vec3 cand = sample_bot_fast(probes[i]);
                float b = cand.b - max(cand.r, cand.g);
                if (b > ref_blue) {
                    ref_bg = cand;
                    ref_blue = b;
                }
            }
            if (ref_blue > 0.05) {
                float vis = clamp(ref_blue, 0.0, 1.0);
                // Upper-right yellow description banner (exact 1:1, uncropped, clear of
                // `MYSTERY BONUS`, player name, center 3D reward icon, and right gold border).
                vec2 d_lo = vec2(252.0, 40.0);
                vec2 d_hi = vec2(410.0, 69.6);
                if (p.x >= d_lo.x && p.x <= d_hi.x && p.y >= d_lo.y && p.y <= d_hi.y) {
                    vec2 src_lo = vec2(0.0, 21.0);
                    vec2 src_hi = vec2(320.0, 81.0);
                    vec2 d_px = mix(src_lo, src_hi, (p - d_lo) / (d_hi - d_lo));
                    vec2 d_uv = d_px / vec2(320.0, 240.0);
                    vec2 d_duv = dp * ((src_hi - src_lo) / (d_hi - d_lo)) / vec2(320.0, 240.0);
                    vec3 bc = sample_bot(d_uv, d_duv);
                    vec3 cn = clamp((bc - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
                    float bg_amt = clamp(cn.b - max(cn.r, cn.g), 0.0, 1.0);
                    float fg_a = (1.0 - bg_amt) * vis;
                    vec3 premul_fg = clamp(cn - bg_amt * vec3(0.0, 0.0, 1.0), 0.0, 1.0) * vis;
                    col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
                }
                // Lower-right optional weapon-choice buttons (`TAKE` / `CONVERT TO HEARTS`):
                // pure `#0000FF` (transparent) on Power/Idol rewards, crisp 1:1 on Weapon rewards!
                vec2 c_lo = vec2(230.0, 134.0);
                vec2 c_hi = vec2(412.0, 182.5);
                if (p.x >= c_lo.x && p.x <= c_hi.x && p.y >= c_lo.y && p.y <= c_hi.y) {
                    vec2 src_lo = vec2(10.0, 160.0);
                    vec2 src_hi = vec2(310.0, 240.0);
                    vec2 c_px = mix(src_lo, src_hi, (p - c_lo) / (c_hi - c_lo));
                    vec2 c_uv = c_px / vec2(320.0, 240.0);
                    vec2 c_duv = dp * ((src_hi - src_lo) / (c_hi - c_lo)) / vec2(320.0, 240.0);
                    vec3 bc = sample_bot(c_uv, c_duv);
                    vec3 cn = clamp((bc - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
                    float bg_amt = clamp(cn.b - max(cn.r, cn.g), 0.0, 1.0);
                    float fg_a = (1.0 - bg_amt) * vis;
                    vec3 premul_fg = clamp(cn - bg_amt * vec3(0.0, 0.0, 1.0), 0.0, 1.0) * vis;
                    col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
                }
            }
        } else {
            // 10. Live Multiplayer Combat HUD:
            col = sample_top(uv, duv);
            // Smoothly slide left & right team strips off the screen edges (`pad1` animates 0 -> 1).
            float team_slide = clamp(crop.pad1, 0.0, 1.0);
            float team_ease = team_slide * team_slide * (3.0 - 2.0 * team_slide);
            float team_off = team_ease * 74.0;
            // Probe 6 empty margins/corners + center so item pickup toasts or active power
            // banners covering `(160, 120)` NEVER drop `ref_blue` and turn HUD backgrounds blue,
            // while full-screen black fades still dim all 6 probes uniformly to 0.
            vec3 ref_bg = sample_bot_fast(vec2(4.0 / 320.0, 4.0 / 240.0));
            float ref_blue = clamp(ref_bg.b - max(ref_bg.r, ref_bg.g), 0.0, 1.0);
            const vec2 hud_probes[5] = vec2[5](
                vec2(316.0 / 320.0, 4.0 / 240.0),
                vec2(160.0 / 320.0, 48.0 / 240.0),
                vec2(160.0 / 320.0, 236.0 / 240.0),
                vec2(316.0 / 320.0, 236.0 / 240.0),
                vec2(160.0 / 320.0, 120.0 / 240.0)
            );
            for (int i = 0; i < 5; i++) {
                vec3 cand = sample_bot_fast(hud_probes[i]);
                float b = clamp(cand.b - max(cand.r, cand.g), 0.0, 1.0);
                if (b > ref_blue) {
                    ref_bg = cand;
                    ref_blue = b;
                }
            }
            float ref_luma = max(ref_bg.r, max(ref_bg.g, ref_bg.b));
            float hud_vis = ref_blue > 0.05
                ? clamp(ref_blue, 0.0, 1.0)
                : smoothstep(0.02, 0.12, ref_luma);
            if (hud_vis > 0.01) {
                comp_glass_box(
                    col, p, dp,
                    vec2(164.0, 4.0), vec2(263.0, 33.0), 5.0,
                    vec4(0.05, 0.06, 0.09, 0.72 * hud_vis),
                    vec4(1.0, 1.0, 1.0, 0.65 * hud_vis),
                    0.8
                );
                if (ref_blue > 0.05) {
                    // Analytical `#0000FF` chroma-key Timer digits (razor-sharp anti-aliased outlines).
                    vec2 t_lo = vec2(176.5, 6.0);
                    vec2 t_hi = vec2(250.0, 19.3);
                    if (p.x >= t_lo.x && p.x <= t_hi.x && p.y >= t_lo.y && p.y <= t_hi.y) {
                        vec2 t_uv = mix(vec2(107.0, 5.0), vec2(217.0, 25.0), (p - t_lo) / (t_hi - t_lo)) / vec2(320.0, 240.0);
                        vec2 t_duv = dp * ((vec2(217.0, 25.0) - vec2(107.0, 5.0)) / (t_hi - t_lo)) / vec2(320.0, 240.0);
                        vec3 bc = sample_bot(t_uv, t_duv);
                        vec3 cn = clamp((bc - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
                        float bg_amt = clamp(cn.b - max(cn.r, cn.g), 0.0, 1.0);
                        float fg_a = (1.0 - bg_amt) * hud_vis;
                        vec3 premul_fg = clamp(cn - bg_amt * vec3(0.0, 0.0, 1.0), 0.0, 1.0) * hud_vis;
                        col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
                    }
                    // Analytical `#0000FF` chroma-key KO pill (no blue edge fringe!).
                    vec2 k_lo = vec2(194.5, 19.3);
                    vec2 k_hi = vec2(232.0, 31.3);
                    if (p.x >= k_lo.x && p.x <= k_hi.x && p.y >= k_lo.y && p.y <= k_hi.y) {
                        vec2 k_uv = mix(vec2(135.0, 25.0), vec2(187.0, 43.0), (p - k_lo) / (k_hi - k_lo)) / vec2(320.0, 240.0);
                        vec2 k_duv = dp * ((vec2(187.0, 43.0) - vec2(135.0, 25.0)) / (k_hi - k_lo)) / vec2(320.0, 240.0);
                        vec3 bc = sample_bot(k_uv, k_duv);
                        vec3 cn = clamp((bc - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
                        float bg_amt = clamp(cn.b - max(cn.r, cn.g), 0.0, 1.0);
                        float fg_a = (1.0 - bg_amt) * hud_vis;
                        vec3 premul_fg = clamp(cn - bg_amt * vec3(0.0, 0.0, 1.0), 0.0, 1.0) * hud_vis;
                        col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
                    }
                    float team_vis = hud_vis * (1.0 - smoothstep(0.65, 1.0, team_ease));
                    if (team_vis > 0.01) {
                        // Analytical `#0000FF` chroma-key player cards:
                        // - Opaque weapon-icon column (`bx < 24.5` left / `bx > 295.5` right) uses tight
                        //   chroma key so bright blue weapons (Beam Claws, etc.) stay 100% vibrant.
                        // - Name + HP strip uses exact analytical `#0000FF` un-premultiplication with a
                        //   0.08 purple-bar floor so KIU's 80%-alpha card plates stay neutral frosted
                        //   white (ZERO blue tint), Dark Team purple HP bars (`b-r ≈ 0.03`) stay 100%
                        //   solid, player names have ZERO shading halos, and empty FFA slots vanish!
                        vec2 l_lo = vec2(6.5 - team_off, 44.5);
                        vec2 l_hi = vec2(68.0 - team_off, 108.5);
                        if (p.x >= l_lo.x && p.x <= l_hi.x && p.y >= l_lo.y && p.y <= l_hi.y) {
                            vec2 c_px = mix(vec2(0.0, 52.0), vec2(100.5, 157.0), (p - l_lo) / (l_hi - l_lo));
                            vec2 c_uv = c_px / vec2(320.0, 240.0);
                            vec2 c_duv = dp * ((vec2(100.5, 157.0) - vec2(0.0, 52.0)) / (l_hi - l_lo)) / vec2(320.0, 240.0);
                            vec3 bc = sample_bot(c_uv, c_duv);
                            vec3 cn = clamp((bc - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
                            float raw_b = clamp(cn.b - max(cn.r, cn.g), 0.0, 1.0);
                            if (c_px.x < 24.5) {
                                float bg_amt = smoothstep(0.68, 0.90, raw_b);
                                float fg_a = (1.0 - bg_amt) * team_vis;
                                vec3 fg_col = clamp((cn - bg_amt * vec3(0.0, 0.0, 1.0)) / max(1.0 - bg_amt, 0.001), 0.0, 1.0);
                                col = mix(col, fg_col, fg_a);
                            } else {
                                float bg_amt = raw_b < 0.08 ? 0.0 : raw_b;
                                float fg_a = (1.0 - bg_amt) * team_vis;
                                vec3 premul_fg = clamp(cn - bg_amt * vec3(0.0, 0.0, 1.0), 0.0, 1.0) * team_vis;
                                col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
                            }
                        }
                        vec2 r_lo = vec2(358.5 + team_off, 44.5);
                        vec2 r_hi = vec2(420.0 + team_off, 108.5);
                        if (p.x >= r_lo.x && p.x <= r_hi.x && p.y >= r_lo.y && p.y <= r_hi.y) {
                            vec2 c_px = mix(vec2(219.5, 52.0), vec2(320.0, 157.0), (p - r_lo) / (r_hi - r_lo));
                            vec2 c_uv = c_px / vec2(320.0, 240.0);
                            vec2 c_duv = dp * ((vec2(320.0, 157.0) - vec2(219.5, 52.0)) / (r_hi - r_lo)) / vec2(320.0, 240.0);
                            vec3 bc = sample_bot(c_uv, c_duv);
                            vec3 cn = clamp((bc - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
                            float raw_b = clamp(cn.b - max(cn.r, cn.g), 0.0, 1.0);
                            if (c_px.x > 295.5) {
                                float bg_amt = smoothstep(0.68, 0.90, raw_b);
                                float fg_a = (1.0 - bg_amt) * team_vis;
                                vec3 fg_col = clamp((cn - bg_amt * vec3(0.0, 0.0, 1.0)) / max(1.0 - bg_amt, 0.001), 0.0, 1.0);
                                col = mix(col, fg_col, fg_a);
                            } else {
                                float bg_amt = raw_b < 0.08 ? 0.0 : raw_b;
                                float fg_a = (1.0 - bg_amt) * team_vis;
                                vec3 premul_fg = clamp(cn - bg_amt * vec3(0.0, 0.0, 1.0), 0.0, 1.0) * team_vis;
                                col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
                            }
                        }
                    }
                    // Bottom-right Powers Tray (`[43.5..137, 198..240]`): analytical `#0000FF` key on the
                    // semi-transparent tray plate + tight key inside opaque power icons so blue power
                    // icons never key out and the rounded white tray has zero blue tint!
                    vec2 pw_lo = vec2(348.8, 203.0);
                    vec2 pw_hi = vec2(420.0, 235.0);
                    if (p.x >= pw_lo.x && p.x <= pw_hi.x && p.y >= pw_lo.y && p.y <= pw_hi.y) {
                        vec2 pw_px = mix(vec2(43.5, 198.0), vec2(137.0, 240.0), (p - pw_lo) / (pw_hi - pw_lo));
                        vec2 pw_uv = pw_px / vec2(320.0, 240.0);
                        vec2 pw_duv = dp * ((vec2(137.0, 240.0) - vec2(43.5, 198.0)) / (pw_hi - pw_lo)) / vec2(320.0, 240.0);
                        vec3 bc = sample_bot(pw_uv, pw_duv);
                        vec3 cn = clamp((bc - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
                        float raw_b = clamp(cn.b - max(cn.r, cn.g), 0.0, 1.0);
                        bool in_active_power = pw_px.x >= 47.0 && pw_px.x <= 84.0 && pw_px.y >= 200.0 && pw_px.y <= 238.0;
                        if (in_active_power) {
                            float bg_amt = smoothstep(0.68, 0.90, raw_b);
                            float fg_a = (1.0 - bg_amt) * hud_vis;
                            vec3 fg_col = clamp((cn - bg_amt * vec3(0.0, 0.0, 1.0)) / max(1.0 - bg_amt, 0.001), 0.0, 1.0);
                            col = mix(col, fg_col, fg_a);
                        } else {
                            float bg_amt = raw_b < 0.08 ? 0.0 : raw_b;
                            float fg_a = (1.0 - bg_amt) * hud_vis;
                            vec3 premul_fg = clamp(cn - bg_amt * vec3(0.0, 0.0, 1.0), 0.0, 1.0) * hud_vis;
                            col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
                        }
                    }
                    // Condensed picked-up item icon (`[176..252, 160..236]` relocated by
                    // `draw_together_match_hud_bot`), docked right above the Powers Tray.
                    // Empty `#0000FF` stays 100% invisible; opaque icons use tight chroma-key so
                    // blue items never key out.
                    vec2 it_lo = vec2(382.0, 162.0);
                    vec2 it_hi = vec2(418.0, 198.0);
                    if (p.x >= it_lo.x && p.x <= it_hi.x && p.y >= it_lo.y && p.y <= it_hi.y) {
                        vec2 it_px = mix(vec2(176.0, 160.0), vec2(252.0, 236.0), (p - it_lo) / (it_hi - it_lo));
                        vec2 it_uv = it_px / vec2(320.0, 240.0);
                        vec2 it_duv = dp * ((vec2(252.0, 236.0) - vec2(176.0, 160.0)) / (it_hi - it_lo)) / vec2(320.0, 240.0);
                        vec3 bc = sample_bot(it_uv, it_duv);
                        vec3 cn = clamp((bc - ref_bg) / ref_blue + vec3(0.0, 0.0, 1.0), 0.0, 1.0);
                        float raw_b = clamp(cn.b - max(cn.r, cn.g), 0.0, 1.0);
                        float bg_amt = smoothstep(0.68, 0.90, raw_b);
                        float fg_a = (1.0 - bg_amt) * hud_vis;
                        vec3 fg_col = clamp((cn - bg_amt * vec3(0.0, 0.0, 1.0)) / max(1.0 - bg_amt, 0.001), 0.0, 1.0);
                        col = mix(col, fg_col, fg_a);
                    }
                } else {
                    comp_keyed(col, p, dp, vec2(176.5, 6.0), vec2(250.0, 19.3), vec2(107.0, 5.0), vec2(217.0, 25.0), true, 6);
                    comp_card(col, p, dp, vec2(194.5, 19.3), vec2(232.0, 31.3), vec2(135.0, 25.0), vec2(187.0, 43.0), true, 3.0, vec4(0.0), 0.0, 0.0);
                    float team_vis = hud_vis * (1.0 - smoothstep(0.65, 1.0, team_ease));
                    if (team_vis > 0.01) {
                        comp_glass_box(col, p, dp, vec2(5.0 - team_off, 44.0), vec2(73.0 - team_off, 108.0), 4.5, vec4(0.04, 0.05, 0.07, 0.48 * team_vis), vec4(1.0, 1.0, 1.0, 0.38 * team_vis), 0.5);
                        comp_keyed(col, p, dp, vec2(7.5 - team_off, 46.5), vec2(70.5 - team_off, 106.0), vec2(0.0, 60.0), vec2(100.5, 157.0), true, 3);
                        comp_glass_box(col, p, dp, vec2(353.0 + team_off, 44.0), vec2(421.0 + team_off, 108.0), 4.5, vec4(0.04, 0.05, 0.07, 0.48 * team_vis), vec4(0.78, 0.67, 1.0, 0.38 * team_vis), 0.5);
                        comp_keyed(col, p, dp, vec2(355.5 + team_off, 46.5), vec2(418.5 + team_off, 106.0), vec2(219.5, 60.0), vec2(320.0, 157.0), true, 3);
                    }
                    comp_card(
                        col, p, dp,
                        vec2(350.0, 203.0), vec2(420.0, 235.0),
                        vec2(45.0, 198.0), vec2(137.0, 240.0),
                        true, 4.5, vec4(1.0, 1.0, 1.0, 0.78 * hud_vis), 0.8, 0.50 * hud_vis
                    );
                }
            }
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
