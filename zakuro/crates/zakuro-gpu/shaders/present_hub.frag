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
//   layout_kind == 7 (IdolToss — Unified 16:9 Idol Toss):
//     Full-bleed 16:9 sky/reveal view with bottom layer chroma-keyed from `#00FF00`
//     (preserving interior warm yellow-green eggs/leaves and de-spilling magenta edges).
//   layout_kind == 8 (MidstageProgress — Unified 16:9 Midstage Loading Screen):
//     Left spinning spiral, right 1:1 Midstage Progress header + stats rows, and
//     full-width 1:1 bottom gray tip banner.
//   layout_kind == 9 (Continue — Unified 16:9 Game Over / Continue?):
//     Pure obsidian `#000000` adaptive 3-phase layout (`pad0`: 0=Phase A cauldron/hearts,
//     1=Phase B `"I'm Finished!"` banner + score card + choices, 2=Phase C recovered loot).
//   layout_kind == 10 (Restart — Unified 16:9 Continue Revival Cutscene):
//     Full-bleed top stage with screen-blended cauldron & roaring flames + top-right
//     Intensity badge.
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


float max3(vec3 c) {
    return max(c.r, max(c.g, c.b));
}

float min3(vec3 c) {
    return min(c.r, min(c.g, c.b));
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

    if (crop.layout_kind == 3) {
        // WeaponSelect (Gear Hub, Weapon Category Select, Weapon List, Power Configurator, & Convert to Hearts):
        vec3 col = sample_top(uv, duv);
        float bot_x0 = crop.pad0;
        bool is_modal = bot_x0 > 50.0;
        bool is_power = !is_modal && crop.pad1 < 0.0;
        bool is_list = !is_modal && crop.pad1 > 0.0 && crop.pad1 < 0.775;
        float bot_s = max(abs(crop.pad1), 0.01);
        float bot_w = 320.0 * bot_s;
        float bot_h = 240.0 * bot_s;
        float bot_y0 = is_modal ? 0.5 * (240.0 - bot_h) : (240.0 - bot_h);
        if (is_modal) {
            col *= 0.26;
        }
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
            float rb_penalty = is_modal ? 0.55 : 3.2;
            float raw_mag = min(c_norm.r, c_norm.b) - c_norm.g - rb_penalty * abs(c_norm.r - c_norm.b);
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

    if (crop.layout_kind == 8) {
        // MidstageProgress (Air -> Land / Boss Battles loading screen):
        //   Bottom strip (`p.y >= 181.0`): full-width 1:1 gray tip banner from native 400x240.
        //   Upper canvas (`p.y < 181.0`): pure `#000000` with left spinning spiral
        //     and right-aligned 1:1 `Midstage Progress` header + stats rows.
        if (p.y >= 181.0) {
            float tx_u = clamp((p.x - 13.33333) / 400.0, 1.0 / 400.0, 399.0 / 400.0);
            vec2 tip_duv = dp / vec2(400.0, 240.0);
            colour = vec4(clamp(sample_top(vec2(tx_u, uv.y), tip_duv), 0.0, 1.0), 1.0);
            return;
        }
        vec3 col = vec3(0.0);
        // Left spinning spiral from unscaled 400x240 top screen at 1:1 circular aspect,
        // relocated to `(106.7, 90.8)` with feathered bounds strictly above the tip strip.
        vec2 sp_top = vec2(p.x + 94.6, p.y + 10.0);
        if (p.x >= 30.0 && p.x <= 184.0 && p.y >= 10.0 && p.y <= 166.0 && sp_top.y < 180.0) {
            float fx = smoothstep(30.0, 54.0, p.x) * (1.0 - smoothstep(160.0, 184.0, p.x));
            float fy = smoothstep(10.0, 26.0, p.y) * (1.0 - smoothstep(150.0, 166.0, p.y));
            vec2 sp_uv = sp_top / vec2(400.0, 240.0);
            vec2 sp_duv = dp / vec2(400.0, 240.0);
            col += sample_top(sp_uv, sp_duv) * (fx * fy);
        }
        // Right header (`bx=[4..176], by=[12..38]` -> `wx=[242..414], wy=[28..54]`, 1:1).
        vec2 hdr_min = vec2(242.0, 28.0);
        vec2 hdr_max = vec2(414.0, 54.0);
        if (p.x >= hdr_min.x && p.x <= hdr_max.x && p.y >= hdr_min.y && p.y <= hdr_max.y) {
            vec2 local = (p - hdr_min) / (hdr_max - hdr_min);
            vec2 buv = vec2(mix(4.0 / 320.0, 176.0 / 320.0, local.x), mix(12.0 / 240.0, 38.0 / 240.0, local.y));
            vec2 bduv = (dp / (hdr_max - hdr_min)) * vec2(172.0 / 320.0, 26.0 / 240.0);
            col += sample_bot(buv, bduv);
        }
        // Right stats rows (`bx=[66..316], by=[108..226]` -> `wx=[148..398], wy=[56..174]`, 1:1).
        vec2 st_min = vec2(148.0, 56.0);
        vec2 st_max = vec2(398.0, 174.0);
        if (p.x >= st_min.x && p.x <= st_max.x && p.y >= st_min.y && p.y <= st_max.y) {
            vec2 local = (p - st_min) / (st_max - st_min);
            vec2 buv = vec2(mix(66.0 / 320.0, 316.0 / 320.0, local.x), mix(108.0 / 240.0, 226.0 / 240.0, local.y));
            vec2 bduv = (dp / (st_max - st_min)) * vec2(250.0 / 320.0, 118.0 / 240.0);
            col += sample_bot(buv, bduv);
        }
        colour = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
    }

    if (crop.layout_kind == 9) {
        // Continue (MenuID 51, 510.zrc — pure `#000000` obsidian split canvas, no chroma key):
        //   pad0 < 0.5         -> Phase A (intro cauldron / heart mountain)
        //   0.5 <= pad0 < 1.5  -> Phase B (`"I'm Finished!"` banner + score card + choices)
        //   pad0 >= 1.5        -> Phase C (Palutena's Hand / `"Recovered Loot"` + list + `OK`)
        vec3 col = vec3(0.0);
        if (crop.pad0 >= 0.5 && crop.pad0 < 1.5) {
            // Phase B banner (`tx=[20..380], ty=[4..46]` -> `wx=[33.33333..393.33333], wy=[3..45]`).
            vec2 ban_min = vec2(33.33333, 3.0);
            vec2 ban_max = vec2(393.33333, 45.0);
            if (p.x >= ban_min.x && p.x <= ban_max.x && p.y >= ban_min.y && p.y <= ban_max.y) {
                vec2 local = (p - ban_min) / (ban_max - ban_min);
                vec2 tuv = vec2(mix(20.0 / 400.0, 380.0 / 400.0, local.x), mix(4.0 / 240.0, 46.0 / 240.0, local.y));
                vec2 tduv = (dp / (ban_max - ban_min)) * vec2(360.0 / 400.0, 42.0 / 240.0);
                col = sample_top(tuv, tduv);
            }
            // Phase B score card (`tx=[78..322], ty=[47..239]` -> `wx=[6..196.6], wy=[56..206]`).
            vec2 sc_min = vec2(6.0, 56.0);
            vec2 sc_max = vec2(196.6, 206.0);
            if (p.x >= sc_min.x && p.x <= sc_max.x && p.y >= sc_min.y && p.y <= sc_max.y) {
                vec2 local = (p - sc_min) / (sc_max - sc_min);
                vec2 tuv = vec2(mix(78.0 / 400.0, 322.0 / 400.0, local.x), mix(47.0 / 240.0, 239.0 / 240.0, local.y));
                vec2 tduv = (dp / (sc_max - sc_min)) * vec2(244.0 / 400.0, 192.0 / 240.0);
                col = sample_top(tuv, tduv);
            }
            // Phase B right bottom choices (`wx=[198..422], wy=[52..220]`).
            vec2 b_min = vec2(198.0, 52.0);
            vec2 b_max = vec2(422.0, 220.0);
            if (p.x >= b_min.x && p.x <= b_max.x && p.y >= b_min.y && p.y <= b_max.y) {
                vec2 buv = (p - b_min) / (b_max - b_min);
                vec2 bduv = dp / (b_max - b_min);
                col = sample_bot(buv, bduv);
            }
        } else if (crop.pad0 >= 1.5) {
            // Phase C left top (`wx=[4..196], wy=[62.4..177.6]`).
            vec2 t_min = vec2(4.0, 62.4);
            vec2 t_max = vec2(196.0, 177.6);
            if (p.x >= t_min.x && p.x <= t_max.x && p.y >= t_min.y && p.y <= t_max.y) {
                vec2 tuv = (p - t_min) / (t_max - t_min);
                vec2 tduv = dp / (t_max - t_min);
                col = sample_top(tuv, tduv);
            }
            // Phase C right bottom recovered loot list + OK (`wx=[198..422], wy=[36..204]`).
            vec2 b_min = vec2(198.0, 36.0);
            vec2 b_max = vec2(422.0, 204.0);
            if (p.x >= b_min.x && p.x <= b_max.x && p.y >= b_min.y && p.y <= b_max.y) {
                vec2 buv = (p - b_min) / (b_max - b_min);
                vec2 bduv = dp / (b_max - b_min);
                col = sample_bot(buv, bduv);
            }
        } else {
            // Phase A left top (`wx=[2..214], wy=[56.4..183.6]`).
            vec2 t_min = vec2(2.0, 56.4);
            vec2 t_max = vec2(214.0, 183.6);
            if (p.x >= t_min.x && p.x <= t_max.x && p.y >= t_min.y && p.y <= t_max.y) {
                vec2 tuv = (p - t_min) / (t_max - t_min);
                vec2 tduv = dp / (t_max - t_min);
                col = sample_top(tuv, tduv);
            }
            // Phase A right bottom (`wx=[218..424], wy=[42.75..197.25]`).
            vec2 b_min = vec2(218.0, 42.75);
            vec2 b_max = vec2(424.0, 197.25);
            if (p.x >= b_min.x && p.x <= b_max.x && p.y >= b_min.y && p.y <= b_max.y) {
                vec2 buv = (p - b_min) / (b_max - b_min);
                vec2 bduv = dp / (b_max - b_min);
                col = sample_bot(buv, bduv);
            }
        }
        colour = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
    }

    if (crop.layout_kind == 10) {
        // Restart (MenuID 53, 530.zrc — fiery revival cutscene):
        //   Full-bleed top stage + bottom-right screen-blended cauldron & flames
        //   + cleanly masked top-right Intensity badge, faded uniformly by top white flash.
        vec3 col = sample_top(uv, duv);
        float top_white = min(
            min3(sample_top(vec2(0.03, 0.05), duv)),
            min3(sample_top(vec2(0.70, 0.05), duv))
        );
        float white_fade = 1.0 - smoothstep(0.60, 0.90, top_white);

        vec2 b_min = vec2(308.0, 136.0);
        vec2 b_max = vec2(422.0, 234.2);
        if (white_fade > 0.001 && p.x >= b_min.x && p.x <= b_max.x && p.y >= b_min.y && p.y <= b_max.y) {
            vec2 local = (p - b_min) / (b_max - b_min);
            vec2 b_px = mix(vec2(88.0, 64.0), vec2(232.0, 188.0), local);
            vec2 b_uv = b_px / vec2(320.0, 240.0);
            vec2 b_duv = (dp / (b_max - b_min)) * vec2(144.0 / 320.0, 124.0 / 240.0);
            vec3 b_col = sample_bot(b_uv, b_duv);
            float r_outer = length((b_px - vec2(160.0, 126.0)) / vec2(66.0, 56.0));
            float flame_a = (1.0 - smoothstep(0.45, 1.0, r_outer)) * white_fade;
            vec3 screen_col = vec3(1.0) - (vec3(1.0) - col) * (vec3(1.0) - b_col * flame_a);
            float r_pot = length((b_px - vec2(160.0, 127.0)) / vec2(52.0, 42.0));
            float pot_a = (1.0 - smoothstep(0.65, 0.92, r_pot)) * smoothstep(0.03, 0.14, max3(b_col)) * white_fade;
            col = mix(screen_col, b_col, pot_a * 0.88);
        }

        // Top-right Intensity badge (`bx=[185..314], by=[0.5..56.0]` -> `wx=[310.0..420.0], wy=[6.0..53.3]`).
        vec2 bg_min = vec2(310.0, 6.0);
        vec2 bg_max = vec2(420.0, 53.3);
        if (white_fade > 0.001 && p.x >= bg_min.x && p.x <= bg_max.x && p.y >= bg_min.y && p.y <= bg_max.y) {
            vec2 local = (p - bg_min) / (bg_max - bg_min);
            vec2 b_px = mix(vec2(185.0, 0.5), vec2(314.0, 56.0), local);
            vec2 buv = b_px / vec2(320.0, 240.0);
            vec2 bduv = (dp / (bg_max - bg_min)) * vec2(129.0 / 320.0, 55.5 / 240.0);
            vec3 b_col = sample_bot(buv, bduv);
            vec2 c_half = vec2(63.15, 22.7);
            vec2 c_center = vec2(249.65, 24.1);
            vec2 q = abs(b_px - c_center) - (c_half - vec2(1.5));
            float cdist = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - 1.5;
            float card_a = 1.0 - smoothstep(-0.6, 0.6, cdist);
            float in_tail_box = step(202.0, b_px.x) * step(b_px.x, 232.0) * step(46.5, b_px.y) * step(b_px.y, 55.5);
            float tail_a = in_tail_box * smoothstep(0.65, 0.88, min3(b_col));
            float ba = max(card_a, tail_a * smoothstep(0.02, 0.08, max3(b_col))) * white_fade;
            col = mix(col, b_col, ba);
        }

        colour = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
    }

    if (crop.layout_kind == 11) {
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
                        raw_key = min(cn.g, cn.b) - cn.r - 1.2 * abs(cn.g - cn.b);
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
