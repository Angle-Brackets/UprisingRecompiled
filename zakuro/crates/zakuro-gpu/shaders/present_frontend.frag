#version 450
// Unified 16:9 Single-Screen Frontend Presenter:
//   Split out from `present_hub.frag` so frontend menus compile independently from
//   Solo/Armory/Pause/Midstage/Continue/Restart and generic `MenuBoard` compositors.
//   layout_kind == 0 (ModeSelect — default fallthrough):
//     Lifts KIU's native bottom-screen interlocking mode buttons (`Solo / StreetPass /
//     Vault / Together / Options / Back / AR / Manual`) at 1:1 pixel aspect over its
//     full-width pastel backdrop, and composites KIU's native top-screen undulating
//     black-wave description banner along the bottom.
//   layout_kind == 2 (FileSelect — Option A Vertical Connected Speech-Bubble Stack):
//     Displays KIU's full-bleed lined rainbow parchment + outer ink filigree + centered
//     1:1 Speech-Bubble Summary above the 3 leather-bound Tomes (`I / II / III`), with
//     KIU's native speech-bubble pointer tail connecting into the selected Tome.
//   layout_kind == 5 (NewFileProfile — 16:9 Side-by-Side Profile Card + Controls):
//     Displays KIU's full-bleed lined rainbow parchment with the Profile Card anchored
//     on the left (`wx ≈ 6..228`) and either chroma-keyed `#00FFFF` `YES / NO` pills +
//     bottom-left `Back` (`pad0 < 1.5`) or a gilded 4:3 framed card (`180x135` at
//     `(238, 37)`) for Birthday Entry (`pad0 == 2`) & Notice dialogs (`pad0 == 3`).
//   layout_kind == 7 (IdolToss — Unified 16:9 Idol Toss):
//     Full-bleed 16:9 sky/reveal view with bottom layer chroma-keyed from `#00FF00`
//     (preserving interior warm yellow-green eggs/leaves and de-spilling magenta edges).
// Compiled via naga (glsl-in -> spv-out) and converted to GLSL 330 for OpenGL via `vulkan_frag_to_gl330`:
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

float max3(vec3 c) {
    return max(c.r, max(c.g, c.b));
}

void main() {
    const float W = 426.66666;
    const float H = 240.0;
    vec2 p = uv * vec2(W, H);
    vec2 dp = max(fwidth(p), vec2(0.05));
    vec2 duv = dp / vec2(W, H);

    if (crop.layout_kind == 2) {
        // FileSelect (Option A — Vertical Connected Speech-Bubble Stack):
        // 1. Native Top-Screen lined rainbow parchment + outer corner vines/wings/wave +
        //    1:1 Speech-Bubble Save Summary in the upper half.
        vec3 col = sample_top(uv, duv);
        bool file_modal = crop.pad0 > 0.5;
        if (file_modal) {
            col *= 0.55;
        }

        // 2. Superimpose KIU's 3 leather-bound Tomes (`I / II / III`), connected speech-bubble
        //    pointer tail (`p.y >= 114.0`, emerging from the black Speech Bubble below text),
        //    `Back`, `How to Play`, and centered sub-prompt modals (`file_modal` unclips `p.y`)
        //    keyed analytically from `#00FFFF` (`0, 1, 1`).
        vec3 ref_bg = sample_bot_fast(vec2(4.0 / W, 4.0 / H));
        float ref_cyan = min(ref_bg.g, ref_bg.b) - ref_bg.r;
        if (ref_cyan > 0.05 && (file_modal || p.y >= 114.0)) {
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

    if (crop.layout_kind == 7) {
        // IdolToss (Unified 16:9 Idol Toss):
        //   pad0 > 0.5 -> Play Coin modal open (dim backdrop to 0.55x)
        //   pad1 > 0.5 -> 3D Idol Reveal active (curtain wiped to #00FF00 + L/R: Details pill)
        vec2 top_uv = vec2(max(uv.x, 0.003), uv.y);
        vec3 col = sample_top(top_uv, duv);
        bool modal_open = crop.pad0 > 0.5;
        bool reveal_active = crop.pad1 > 0.5;
        if (modal_open) {
            col *= 0.55;
        }

        vec3 ref_bg = sample_bot_fast(vec2(160.0 / W, 12.0 / H));
        float ref_green = ref_bg.g - max(ref_bg.r, ref_bg.b);
        const vec2 probes[3] = vec2[3](
            vec2(340.0 / W, 12.0 / H),
            vec2(8.0 / W, 120.0 / H),
            vec2(340.0 / W, 120.0 / H)
        );
        for (int i = 0; i < 3; i++) {
            vec3 cand = sample_bot_fast(probes[i]);
            float g = cand.g - max(cand.r, cand.b);
            if (g > ref_green) {
                ref_bg = cand;
                ref_green = g;
            }
        }
        if (ref_green > 0.05) {
            vec3 b_col = sample_bot(uv, duv);
            vec3 c_norm = clamp((b_col - ref_bg) / ref_green + vec3(0.0, 1.0, 0.0), 0.0, 1.0);
            vec2 bot_size = max(vec2(textureSize(sampler2D(bot_screen, screen_sampler), 0)), vec2(1.0));
            vec2 step_uv = vec2(0.75) / bot_size;
            vec3 n0 = clamp((sample_bot_fast(uv + vec2(step_uv.x, 0.0)) - ref_bg) / ref_green + vec3(0.0, 1.0, 0.0), 0.0, 1.0);
            vec3 n1 = clamp((sample_bot_fast(uv - vec2(step_uv.x, 0.0)) - ref_bg) / ref_green + vec3(0.0, 1.0, 0.0), 0.0, 1.0);
            vec3 n2 = clamp((sample_bot_fast(uv + vec2(0.0, step_uv.y)) - ref_bg) / ref_green + vec3(0.0, 1.0, 0.0), 0.0, 1.0);
            vec3 n3 = clamp((sample_bot_fast(uv - vec2(0.0, step_uv.y)) - ref_bg) / ref_green + vec3(0.0, 1.0, 0.0), 0.0, 1.0);
            bool near_chroma =
                (n0.g - max(n0.r, n0.b) > 0.72) ||
                (n1.g - max(n1.r, n1.b) > 0.72) ||
                (n2.g - max(n2.r, n2.b) > 0.72) ||
                (n3.g - max(n3.r, n3.b) > 0.72);
            bool in_new_bar = (p.x < 150.0 && p.y < 28.0 && !reveal_active);
            bool protect_warm_green = !in_new_bar && !near_chroma && (c_norm.r > c_norm.b + 0.06);
            float bg_amt = protect_warm_green
                ? 0.0
                : clamp(c_norm.g - max(c_norm.r, c_norm.b), 0.0, 1.0);
            float fg_a = (1.0 - bg_amt) * clamp(ref_green, 0.0, 1.0);
            vec3 premul_fg = clamp(c_norm - bg_amt * vec3(0.0, 1.0, 0.0), 0.0, 1.0) * clamp(ref_green, 0.0, 1.0);
            if (modal_open) {
                float mx = smoothstep(97.0, 100.0, p.x) * (1.0 - smoothstep(326.5, 329.5, p.x));
                float my = smoothstep(35.5, 38.5, p.y) * (1.0 - smoothstep(193.0, 195.0, p.y));
                float in_modal = mx * my;
                bool in_coin_pill = (p.x <= 78.0 && p.y >= 28.0 && p.y <= 64.0);
                float dim = in_coin_pill ? 1.0 : mix(0.55, 1.0, in_modal);
                premul_fg *= dim;
            }
            col = clamp(col * (1.0 - fg_a) + premul_fg, 0.0, 1.0);
        }
        colour = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
    }

    // ModeSelect (default fallthrough, layout_kind == 0):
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
}
