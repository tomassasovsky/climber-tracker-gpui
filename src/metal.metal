// Draws a part of a stored frame at the size of the screen: turned upright, straightened and graded.
// See `metal.rs`, and `Canvas` in `render.rs`, which does the same on the processor.

#include <metal_stdlib>
using namespace metal;

struct Shot {
  float2 corner;
  float2 scale;
  float2 stored;
  float2 lens_centre;
  float lens_radius;
  float lens_scale;
  float lens_amount;
  float ten_bits;
  float grade;
  uint lut_size;
  uint turns;
  uint samples;
  float ten_bits_out;
};

// Where a place in the output is stored. Both count in pixels from the top left corner.
static float2 place(constant Shot &shot, float2 at) {
  float2 p = shot.corner + at * shot.scale;
  if (shot.lens_amount != 0.) {
    float2 d = (p - shot.lens_centre) * shot.lens_scale / shot.lens_radius;
    float root = sqrt(max(1. + 4. * shot.lens_amount * dot(d, d), 0.));
    p = shot.lens_centre + d * 2. * shot.lens_radius / (1. + root);
  }
  switch (shot.turns) {
  case 0:
    return p;
  case 1:
    return float2(p.y, shot.stored.y - p.x);
  case 2:
    return shot.stored - p;
  default:
    return float2(shot.stored.x - p.y, p.x);
  }
}

static float3 graded(constant Shot &shot, device const float4 *lut, float3 colour) {
  uint size = shot.lut_size;
  float3 at = clamp(colour, 0., 1.) * float(size - 1);
  uint3 i = min(uint3(at), size - 2);
  float3 f = at - float3(i);
  uint base = i.x + size * (i.y + size * i.z);
  uint g = size, b = size * size;
  float3 low = mix(mix(lut[base].rgb, lut[base + 1].rgb, f.x),
                   mix(lut[base + g].rgb, lut[base + g + 1].rgb, f.x), f.y);
  float3 high = mix(mix(lut[base + b].rgb, lut[base + b + 1].rgb, f.x),
                    mix(lut[base + b + g].rgb, lut[base + b + g + 1].rgb, f.x), f.y);
  return mix(colour, mix(low, high, f.z), shot.grade);
}

constexpr sampler smooth(coord::pixel, filter::linear, address::clamp_to_edge);

// Colour samples sit on the left of each pair of pixels, and halfway down.
static float2 colour_place(float2 p) { return float2((p.x + 0.5) / 2., p.y / 2.); }

// Between 10-bit BT.709 values in video range, and red, green and blue from 0 to 1.
static float3 to_rgb(float3 yuv) {
  float l = (yuv.x - 64.) / 876.;
  float2 c = (yuv.yz - 512.) / 896.;
  return float3(l + 1.5748 * c.y, l - 0.187324 * c.x - 0.468124 * c.y, l + 1.8556 * c.x);
}
static float3 to_yuv(float3 rgb) {
  float l = dot(rgb, float3(0.2126, 0.7152, 0.0722));
  return float3(l * 876. + 64., (rgb.b - l) / 1.8556 * 896. + 512.,
                (rgb.r - l) / 1.5748 * 896. + 512.);
}

// A whole 10-bit value as it is written. Formats with 8 bits round it once more.
static float stored_value(float value, constant Shot &shot) {
  value = clamp(value, 0., 1023.);
  return (shot.ten_bits_out > 1021. ? floor(value + 0.5) : value) / shot.ten_bits_out;
}

// Draws two by two pixels for the screen. They share their colour samples.
kernel void draw_for_screen(texture2d<float> light [[texture(0)]],
                 texture2d<float> colour [[texture(1)]],
                 texture2d<float, access::write> light_out [[texture(2)]],
                 texture2d<float, access::write> colour_out [[texture(3)]],
                 constant Shot &shot [[buffer(0)]],
                 device const float4 *lut [[buffer(1)]],
                 uint2 block [[thread_position_in_grid]]) {
  float2 both = 0.;
  for (uint n = 0; n < 4; n++) {
    uint2 pixel = block * 2 + uint2(n & 1, n >> 1);
    float3 yuv = 0.;
    for (uint j = 0; j < shot.samples; j++) {
      for (uint i = 0; i < shot.samples; i++) {
        float2 inside = (float2(i, j) + 0.5) / float(shot.samples);
        float2 p = place(shot, float2(pixel) + inside);
        yuv.x += light.sample(smooth, p).r;
        yuv.yz += colour.sample(smooth, colour_place(p)).rg;
      }
    }
    yuv *= shot.ten_bits / float(shot.samples * shot.samples);
    float3 rgb = to_rgb(yuv);
    if (shot.lut_size > 0) {
      rgb = graded(shot, lut, rgb);
    }
    rgb = clamp(rgb, 0., 1.);
    // GPUI turns these back into RGB with the numbers for BT.601 at full range.
    float y = dot(rgb, float3(0.299, 0.587, 0.114));
    light_out.write(float4(y), pixel);
    both += float2((rgb.b - y) / 1.772, (rgb.r - y) / 1.402);
  }
  colour_out.write(float4(both / 4. + 0.5, 0., 0.), block);
}

// Draws two by two pixels for an encoder. Without a LUT the stored values are never turned into RGB.
kernel void draw_for_film(texture2d<float> light [[texture(0)]],
                          texture2d<float> colour [[texture(1)]],
                          texture2d<float, access::write> light_out [[texture(2)]],
                          texture2d<float, access::write> colour_out [[texture(3)]],
                          constant Shot &shot [[buffer(0)]],
                          device const float4 *lut [[buffer(1)]],
                          uint2 block [[thread_position_in_grid]]) {
  float2 corner = float2(block * 2);
  float2 both = 0.;
  if (shot.lut_size == 0) {
    for (uint n = 0; n < 4; n++) {
      uint2 pixel = uint2(n & 1, n >> 1);
      float l = light.sample(smooth, place(shot, corner + float2(pixel) + 0.5)).r * shot.ten_bits;
      light_out.write(float4(stored_value(l, shot)), block * 2 + pixel);
    }
    float2 p = place(shot, corner + float2(0.5, 1.));
    both = colour.sample(smooth, colour_place(p)).rg * shot.ten_bits;
  } else {
    // Colours are mixed from the pixel on the left, this one and the one on the right, of both rows.
    for (int row = 0; row < 2; row++) {
      for (int x = -1; x < 2; x++) {
        float2 at = float2(max(corner.x + float(x), 0.), corner.y + float(row)) + 0.5;
        float2 p = place(shot, at);
        float3 yuv = float3(light.sample(smooth, p).r, colour.sample(smooth, colour_place(p)).rg);
        yuv = to_yuv(graded(shot, lut, to_rgb(yuv * shot.ten_bits)));
        both += yuv.yz * (x == 0 ? 2. : 1.) / 8.;
        if (x >= 0) {
          light_out.write(float4(stored_value(yuv.x, shot)), block * 2 + uint2(x, row));
        }
      }
    }
  }
  colour_out.write(float4(stored_value(both.x, shot), stored_value(both.y, shot), 0., 0.), block);
}
