#version 450
// Generic Declarative 16:9 MenuBoard Presenter (`ScreenLayout::MenuBoard`):
//   Composites any TOML-defined KIU submenu (`Options`, `Vault`, `Records`, etc.)
//   over the live top screen inside `crop.bot_rect` (`x, y, w, h` in 426.66666 x 240.0):
//     crop.pad0 = chroma mode (0=opaque rect, 1=magenta, 2=cyan, 3=green, 4=blue)
//     crop.pad1 = modal top-screen dimming (0.0..1.0)
// Compiled via naga (glsl-in -> spv-out) and converted to GLSL 330 for OpenGL via `vulkan_frag_to_gl330`:
//   binding 0: top_screen (SAMPLED_IMAGE)
//   binding 1: bot_screen (SAMPLED_IMAGE)
//   binding 2: screen_sampler (SAMPLER)

layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 colour;

layout(set = 0, binding = 0) uniform texture2D top_screen;
layout(set = 0, binding = 1) uniform texture2D bot_screen;
layout(set = 0, binding = 2) uniform sampler screen_sampler;

layout(push_constant) uniform BoardCrop {
    vec4 top_area;
    vec4 top_bounds;
    vec4 bot_area;
    vec4 bot_bounds;
    float pad0;
    float pad1;
    int pad2;
    int mode;
    vec4 bot_rect;
    vec4 tab_rect;
    vec4 extra; // x = tab_dir (+1 right chevron, -1 left chevron), y = ar_text_lift (0..1), z = list_tab_mode (0 hidden, +1 list, -1 card)
} crop;

float sd_segment(vec2 p, vec2 a, vec2 b) {
    vec2 pa = p - a;
    vec2 ba = b - a;
    float h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-6), 0.0, 1.0);
    return length(pa - ba * h);
}

float sd_rounded_left_box(vec2 p, vec2 half_size, float rad) {
    vec2 q = p;
    float r = (q.x < 0.0) ? rad : 0.0;
    vec2 d = abs(q) - half_size + vec2(r, r);
    return min(max(d.x, d.y), 0.0) + length(max(d, vec2(0.0))) - r;
}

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

void main() {
    const float W = 426.66666;
    const float H = 240.0;
    vec2 p = uv * vec2(W, H);
    vec2 dp = max(fwidth(p), vec2(0.05));
    vec2 duv = dp / vec2(W, H);

    // MenuBoard (generic declarative 16:9 single-screen menu board):
    //   crop.pad0     = chroma mode (0=opaque rect, 1=magenta, 2=cyan, 3=green, 4=blue)
    //   crop.pad1     = modal top-screen dimming (0.0..1.0)
    //   crop.bot_rect = placement rectangle (x, y, w, h) inside 426.66666 x 240.0
    vec3 col = sample_top(uv, duv);
    float dim = clamp(crop.pad1, 0.0, 1.0);
    col *= (1.0 - dim);

    vec2 b_min = crop.bot_rect.xy;
    vec2 b_size = max(crop.bot_rect.zw, vec2(1.0));
    vec2 b_max = b_min + b_size;
    if (p.x >= b_min.x && p.x <= b_max.x && p.y >= b_min.y && p.y <= b_max.y) {
        vec2 local_uv = (p - b_min) / b_size;
        vec2 local_duv = dp / b_size;
        int cmode = int(floor(crop.pad0 + 0.5));
        if (cmode == 0) {
            col = sample_bot(local_uv, local_duv);
        } else {
            const vec2 probes[8] = vec2[8](
                vec2(318.0 / 320.0, 2.0 / 240.0),
                vec2(2.0 / 320.0, 2.0 / 240.0),
                vec2(318.0 / 320.0, 238.0 / 240.0),
                vec2(72.0 / 320.0, 236.0 / 240.0),
                vec2(160.0 / 320.0, 2.0 / 240.0),
                vec2(160.0 / 320.0, 238.0 / 240.0),
                vec2(2.0 / 320.0, 120.0 / 240.0),
                vec2(318.0 / 320.0, 120.0 / 240.0)
            );
            vec3 ref_bg = vec3(0.0);
            float ref_amt = 0.0;
            for (int i = 0; i < 8; i++) {
                vec3 cand = sample_bot_fast(probes[i]);
                float amt = 0.0;
                if (cmode == 1) {
                    amt = min(cand.r, cand.b) - cand.g;
                } else if (cmode == 2) {
                    amt = min(cand.g, cand.b) - cand.r;
                } else if (cmode == 3) {
                    amt = cand.g - max(cand.r, cand.b);
                } else {
                    amt = cand.b - max(cand.r, cand.g);
                }
                if (amt > ref_amt) {
                    ref_bg = cand;
                    ref_amt = amt;
                }
            }
            if (ref_amt > 0.04) {
                vec3 b_col = sample_bot(local_uv, local_duv);
                vec3 key_rgb = vec3(1.0, 0.0, 1.0);
                if (cmode == 2) {
                    key_rgb = vec3(0.0, 1.0, 1.0);
                } else if (cmode == 3) {
                    key_rgb = vec3(0.0, 1.0, 0.0);
                } else if (cmode == 4) {
                    key_rgb = vec3(0.0, 0.0, 1.0);
                }
                vec3 cn = clamp((b_col - ref_bg) / ref_amt + key_rgb, 0.0, 1.0);
                float raw_key = 0.0;
                if (cmode == 1) {
                    raw_key = min(cn.r, cn.b) - cn.g - 1.8 * abs(cn.r - cn.b);
                } else if (cmode == 2) {
                    raw_key = min(cn.g, cn.b) - cn.r - 0.35 * abs(cn.g - cn.b);
                } else if (cmode == 3) {
                    raw_key = cn.g - max(cn.r, cn.b);
                } else {
                    raw_key = cn.b - max(1.45 * cn.r, 1.65 * cn.g);
                }
                float bg_amt = clamp((raw_key - 0.01) / 0.99, 0.0, 1.0);
                float ref_clamped = clamp(ref_amt, 0.0, 1.0);
                float fg_a = (1.0 - bg_amt) * ref_clamped;
                vec3 fg_unpremul = clamp(cn - bg_amt * key_rgb, 0.0, 1.0);
                if (bg_amt > 0.01) {
                    if (cmode == 1) {
                        float sp = max(min(fg_unpremul.r, fg_unpremul.b) - fg_unpremul.g, 0.0);
                        fg_unpremul.r -= sp * 0.65;
                        fg_unpremul.b -= sp * 0.65;
                    } else if (cmode == 2) {
                        float sp = max(min(fg_unpremul.g, fg_unpremul.b) - fg_unpremul.r, 0.0);
                        fg_unpremul.g -= sp * 0.65;
                        fg_unpremul.b -= sp * 0.65;
                    } else if (cmode == 3) {
                        float sp = max(fg_unpremul.g - max(fg_unpremul.r, fg_unpremul.b), 0.0);
                        fg_unpremul.g -= sp;
                    }
                }
                vec3 top_col = col;
                vec3 premul_fg = clamp(fg_unpremul, 0.0, 1.0) * ref_clamped;
                // Optional AR Cards readability lift: gently brighten dark-green UI text
                // when composited over dark/no-camera top pixels (leaving neutral black Back intact).
                if (crop.extra.y > 0.001 && fg_a > 0.01) {
                    float top_luma = dot(top_col, vec3(0.299, 0.587, 0.114));
                    float green_dom = max(fg_unpremul.g - fg_unpremul.r, fg_unpremul.g - fg_unpremul.b);
                    if (fg_unpremul.g > fg_unpremul.r + 0.025 && fg_unpremul.g > fg_unpremul.b + 0.01 && green_dom > 0.025) {
                        float dark_amt = smoothstep(0.30, 0.08, top_luma);
                        vec3 lifted = mix(fg_unpremul, vec3(0.76, 0.94, 0.78), clamp(crop.extra.y * dark_amt, 0.0, 0.85));
                        premul_fg = clamp(lifted, 0.0, 1.0) * ref_clamped;
                    }
                }
                col = clamp(top_col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
            }
        }
    }

    // Optional sleek teal SDF pull-tab(s) for collapsible boards (e.g. Idols lore card).
    if (crop.tab_rect.z > 0.5 && crop.tab_rect.w > 0.5) {
        vec2 t_min = crop.tab_rect.xy;
        vec2 t_size = crop.tab_rect.zw;
        vec2 t_half = t_size * 0.5;
        vec2 t_center = t_min + t_half;
        vec2 lp = p - t_center;
        float aa = max(length(dp) * 0.7, 0.12);
        float sd = sd_rounded_left_box(lp, t_half, min(4.0, t_half.y * 0.5));
        float fill_a = (1.0 - smoothstep(-aa, aa, sd)) * 0.94;
        if (fill_a > 0.001) {
            vec3 tab_col = vec3(0.114, 0.349, 0.349);
            // Crisp pale-teal border on left/top/bottom edges (skip right edge flush to card/screen).
            float on_right = smoothstep(t_half.x - 1.2, t_half.x - 0.15, lp.x);
            float border = (1.0 - smoothstep(0.0, 0.65 + aa, abs(sd))) * (1.0 - on_right);
            tab_col = mix(tab_col, vec3(0.659, 0.808, 0.784), clamp(border, 0.0, 1.0));
            // Centered anti-aliased chevron (> when crop.extra.x >= 0, < when negative).
            float dir = (crop.extra.x >= 0.0) ? 1.0 : -1.0;
            float cw = 2.0 * dir;
            float ch = 3.7;
            float d1 = sd_segment(lp, vec2(-cw, -ch), vec2(cw, 0.0));
            float d2 = sd_segment(lp, vec2(cw, 0.0), vec2(-cw, ch));
            float chev = 1.0 - smoothstep(0.45 - aa * 0.5, 0.75 + aa * 0.5, min(d1, d2));
            tab_col = mix(tab_col, vec3(0.957, 0.980, 0.973), chev);
            col = mix(col, tab_col, fill_a);
        }
        // Dedicated Idol List / Detail toggle pill directly below the collapse tab.
        if (abs(crop.extra.z) > 0.5) {
            vec2 l_min = vec2(t_min.x, t_min.y + t_size.y + 6.0);
            vec2 l_center = l_min + t_half;
            vec2 llp = p - l_center;
            float lsd = sd_rounded_left_box(llp, t_half, min(4.0, t_half.y * 0.5));
            float lfill_a = (1.0 - smoothstep(-aa, aa, lsd)) * 0.94;
            if (lfill_a > 0.001) {
                vec3 lcol = vec3(0.114, 0.349, 0.349);
                float lon_right = smoothstep(t_half.x - 1.2, t_half.x - 0.15, llp.x);
                float lborder = (1.0 - smoothstep(0.0, 0.65 + aa, abs(lsd))) * (1.0 - lon_right);
                lcol = mix(lcol, vec3(0.659, 0.808, 0.784), clamp(lborder, 0.0, 1.0));
                float icon = 0.0;
                if (crop.extra.z > 0.0) {
                    // Unmistakable 3-row list icon (bullet + bar) when viewing Detail -> opens List.
                    float b0 = length(llp - vec2(-2.6, -3.4));
                    float b1 = length(llp - vec2(-2.6, 0.0));
                    float b2 = length(llp - vec2(-2.6, 3.4));
                    float bullets = 1.0 - smoothstep(0.55 - aa * 0.5, 0.85 + aa * 0.5, min(b0, min(b1, b2)));
                    float r0 = sd_segment(llp, vec2(-0.8, -3.4), vec2(2.8, -3.4));
                    float r1 = sd_segment(llp, vec2(-0.8, 0.0), vec2(2.8, 0.0));
                    float r2 = sd_segment(llp, vec2(-0.8, 3.4), vec2(2.8, 3.4));
                    float bars = 1.0 - smoothstep(0.42 - aa * 0.5, 0.72 + aa * 0.5, min(r0, min(r1, r2)));
                    icon = max(bullets, bars);
                } else {
                    // Crisp small card icon when viewing List -> returns to Lore Detail.
                    vec2 box_d = abs(llp) - vec2(2.8, 3.8);
                    float outline_d = abs(min(max(box_d.x, box_d.y), 0.0) + length(max(box_d, vec2(0.0))));
                    float frame = 1.0 - smoothstep(0.35 - aa * 0.5, 0.65 + aa * 0.5, outline_d);
                    float t0 = sd_segment(llp, vec2(-1.4, -1.3), vec2(1.4, -1.3));
                    float t1 = sd_segment(llp, vec2(-1.4, 1.3), vec2(1.4, 1.3));
                    float lines = 1.0 - smoothstep(0.35 - aa * 0.5, 0.62 + aa * 0.5, min(t0, t1));
                    icon = max(frame, lines);
                }
                lcol = mix(lcol, vec3(0.957, 0.980, 0.973), clamp(icon, 0.0, 1.0));
                col = mix(col, lcol, lfill_a);
            }
        }
    }
    colour = vec4(clamp(col, 0.0, 1.0), 1.0);
}
