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
                vec3 premul_fg = clamp(fg_unpremul, 0.0, 1.0) * ref_clamped;
                col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
            }
        }
    }
    colour = vec4(clamp(col, 0.0, 1.0), 1.0);
}
