// Draws a part of a stored frame: turned upright, straightened and graded, for the screen or for an encoder.
// See `chip.rs`, and `Canvas` in `render.rs`, which does the same on the processor.

struct Shot {
    corner: vec2f,
    scale: vec2f,
    stored: vec2f,
    lens_centre: vec2f,
    lens_radius: f32,
    lens_scale: f32,
    lens_amount: f32,
    ten_bits: f32,
    grade: f32,
    lut_size: u32,
    turns: u32,
    samples: u32,
    // The size of the output, in pixels.
    size: vec2u,
    // The length of a row of brightness in the output, in words.
    row: u32,
    // 1 for 10 bits, 0 for 8.
    deep: u32,
    // 1 if the two colour values are stored apart.
    split: u32,
}

@group(0) @binding(0) var<uniform> shot: Shot;
@group(0) @binding(1) var light_plane: texture_2d<u32>;
@group(0) @binding(2) var first_plane: texture_2d<u32>;
@group(0) @binding(3) var second_plane: texture_2d<u32>;
@group(0) @binding(4) var<storage, read> lut: array<vec4f>;
@group(0) @binding(5) var<storage, read_write> output: array<u32>;

// Where a place in the output is stored. Both count in pixels from the top left corner.
fn place(at: vec2f) -> vec2f {
    var p = shot.corner + at * shot.scale;
    if shot.lens_amount != 0. {
        let d = (p - shot.lens_centre) * shot.lens_scale / shot.lens_radius;
        let root = sqrt(max(1. + 4. * shot.lens_amount * dot(d, d), 0.));
        p = shot.lens_centre + d * 2. * shot.lens_radius / (1. + root);
    }
    switch shot.turns {
        case 0u: { return p; }
        case 1u: { return vec2f(p.y, shot.stored.y - p.x); }
        case 2u: { return shot.stored - p; }
        default: { return vec2f(shot.stored.x - p.y, p.x); }
    }
}

// The interpolated 10-bit values of a plane. Whole coordinates are sample centres.
fn sample(plane: texture_2d<u32>, at: vec2f) -> vec2f {
    let last = vec2f(textureDimensions(plane)) - 1.;
    let p = clamp(at, vec2f(0.), last);
    let low = min(floor(p), last - 1.);
    let f = p - low;
    let i = vec2i(low);
    let a = vec2f(textureLoad(plane, i, 0).rg);
    let b = vec2f(textureLoad(plane, i + vec2i(1, 0), 0).rg);
    let c = vec2f(textureLoad(plane, i + vec2i(0, 1), 0).rg);
    let d = vec2f(textureLoad(plane, i + vec2i(1, 1), 0).rg);
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y) * shot.ten_bits;
}

fn light(p: vec2f) -> f32 {
    return sample(light_plane, p - 0.5).x;
}

// Colour samples sit on the left of each pair of pixels, and halfway down.
fn colour(p: vec2f) -> vec2f {
    let at = vec2f((p.x - 0.5) / 2., (p.y - 1.) / 2.);
    let first = sample(first_plane, at);
    if shot.split == 0u {
        return first;
    }
    return vec2f(first.x, sample(second_plane, at).x);
}

// Between 10-bit BT.709 values in video range, and red, green and blue from 0 to 1.
fn to_rgb(yuv: vec3f) -> vec3f {
    let l = (yuv.x - 64.) / 876.;
    let c = (yuv.yz - 512.) / 896.;
    return vec3f(l + 1.5748 * c.y, l - 0.187324 * c.x - 0.468124 * c.y, l + 1.8556 * c.x);
}

fn to_yuv(rgb: vec3f) -> vec3f {
    let l = dot(rgb, vec3f(0.2126, 0.7152, 0.0722));
    return vec3f(l * 876. + 64., (rgb.b - l) / 1.8556 * 896. + 512., (rgb.r - l) / 1.5748 * 896. + 512.);
}

fn graded(colour: vec3f) -> vec3f {
    let size = shot.lut_size;
    let at = clamp(colour, vec3f(0.), vec3f(1.)) * f32(size - 1u);
    let i = min(vec3u(at), vec3u(size - 2u));
    let f = at - vec3f(i);
    let n = i.x + size * (i.y + size * i.z);
    let g = size;
    let b = size * size;
    let low = mix(mix(lut[n], lut[n + 1u], f.x), mix(lut[n + g], lut[n + g + 1u], f.x), f.y);
    let high = mix(mix(lut[n + b], lut[n + b + 1u], f.x), mix(lut[n + b + g], lut[n + b + g + 1u], f.x), f.y);
    return mix(colour, mix(low, high, f.z).rgb, shot.grade);
}

// One pixel, as blue, green, red and opacity.
@compute @workgroup_size(8, 8)
fn draw_for_screen(@builtin(global_invocation_id) id: vec3u) {
    if any(id.xy >= shot.size) {
        return;
    }
    var yuv = vec3f(0.);
    for (var j = 0u; j < shot.samples; j++) {
        for (var i = 0u; i < shot.samples; i++) {
            let inside = (vec2f(f32(i), f32(j)) + 0.5) / f32(shot.samples);
            let p = place(vec2f(id.xy) + inside);
            yuv += vec3f(light(p), colour(p));
        }
    }
    var rgb = to_rgb(yuv / f32(shot.samples * shot.samples));
    if shot.lut_size > 0u {
        rgb = graded(rgb);
    }
    output[id.y * shot.size.x + id.x] = pack4x8unorm(vec4f(rgb.bgr, 1.));
}

fn whole(value: f32) -> u32 {
    if shot.deep == 1u {
        return u32(clamp(value, 0., 1023.) + 0.5) << 6u;
    }
    return u32(clamp(value / 4., 0., 255.) + 0.5);
}

// Writes four values next to each other, starting `x` values into a row.
fn write(row_start: u32, x: u32, v: vec4f) {
    if shot.deep == 1u {
        output[row_start + x / 2u] = whole(v.x) | (whole(v.y) << 16u);
        output[row_start + x / 2u + 1u] = whole(v.z) | (whole(v.w) << 16u);
    } else {
        output[row_start + x / 4u] = whole(v.x) | (whole(v.y) << 8u) | (whole(v.z) << 16u) | (whole(v.w) << 24u);
    }
}

// Four by two pixels, with the two pairs of colour values that belong to them. Without a LUT the stored values are
// never turned into RGB. The rows of colours follow those of brightness.
@compute @workgroup_size(8, 8)
fn draw_for_film(@builtin(global_invocation_id) id: vec3u) {
    let x = id.x * 4u;
    let y = id.y * 2u;
    if x >= shot.size.x || y >= shot.size.y {
        return;
    }
    let corner = vec2f(f32(x), f32(y));
    var colours = vec4f(0.);
    for (var row = 0u; row < 2u; row++) {
        var l = vec4f(0.);
        if shot.lut_size == 0u {
            for (var i = 0u; i < 4u; i++) {
                l[i] = light(place(corner + vec2f(f32(i), f32(row)) + 0.5));
            }
        } else {
            // Colours are mixed from the pixel on the left, this one and the one on the right, of both rows.
            for (var i = -1; i < 4; i++) {
                let p = place(vec2f(max(corner.x + f32(i), 0.), corner.y + f32(row)) + 0.5);
                let yuv = to_yuv(graded(to_rgb(vec3f(light(p), colour(p)))));
                if i >= 0 {
                    l[i] = yuv.x;
                }
                if i < 2 {
                    colours += vec4f(yuv.yz, 0., 0.) * select(1., 2., i == 0) / 8.;
                }
                if i > 0 {
                    colours += vec4f(0., 0., yuv.yz) * select(1., 2., i == 2) / 8.;
                }
            }
        }
        write((y + row) * shot.row, x, l);
    }
    if shot.lut_size == 0u {
        colours = vec4f(colour(place(corner + vec2f(0.5, 1.))), colour(place(corner + vec2f(2.5, 1.))));
    }
    write((shot.size.y + id.y) * shot.row, x, colours);
}
