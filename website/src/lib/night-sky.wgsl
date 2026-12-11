import { hash2 } from "@vgpu/wgsl-std/hash";
import { fbmSimplex2d } from "@vgpu/wgsl-std/noise/simplex";

struct Sky {
  size: vec2f,
  progress: f32,
}

@group(0) @binding(0) var<uniform> sky: Sky;

fn easeOut(t: f32) -> f32 {
  let u = 1.0 - clamp(t, 0.0, 1.0);
  return 1.0 - u * u * u * u * u;
}

fn glow(d: f32, inner: vec3f, innerAlpha: f32, outer: vec3f, outerAlpha: f32, mid: f32, end: f32) -> vec4f {
  if (d < mid) {
    let t = d / mid;
    return vec4f(mix(inner, outer, t), mix(innerAlpha, outerAlpha, t));
  }
  let t = clamp((d - mid) / (end - mid), 0.0, 1.0);
  return vec4f(outer, mix(outerAlpha, 0.0, t));
}

// assets/nightly's sky.svg, as download.astro's --night draws it.
fn gradient(p: vec2f, size: vec2f) -> vec3f {
  let dir = vec2f(0.6428, 0.7660);
  let span = abs(size.x * dir.x) + abs(size.y * dir.y);
  let t = clamp(dot(p - size * 0.5, dir) / span + 0.5, 0.0, 1.0);
  let navy = vec3f(5.0, 11.0, 36.0) / 255.0;
  let indigo = vec3f(20.0, 18.0, 74.0) / 255.0;
  let violet = vec3f(58.0, 22.0, 104.0) / 255.0;
  var color = select(mix(indigo, violet, (t - 0.45) / 0.55), mix(navy, indigo, t / 0.45), t < 0.45);

  let blue = glow(
    length((p - size * vec2f(0.8, 0.1)) / (size * vec2f(1.2, 0.9))),
    vec3f(91.0, 123.0, 255.0) / 255.0, 0.5,
    vec3f(59.0, 63.0, 181.0) / 255.0, 0.18,
    0.5, 0.75,
  );
  color = mix(color, blue.rgb, blue.a);
  let purple = glow(
    length((p - size * vec2f(0.2, 1.0)) / (size * vec2f(1.1, 1.0))),
    vec3f(177.0, 79.0, 224.0) / 255.0, 0.42,
    vec3f(106.0, 43.0, 168.0) / 255.0, 0.15,
    0.55, 0.8,
  );
  return mix(color, purple.rgb, purple.a);
}

// The icon's stars: one square per lit cell, 2 to 5 px, at the icon's three strengths.
// Returns (alpha, seed) and zero off a star.
fn star(p: vec2f) -> vec2f {
  let cellSize = 52.0;
  let cell = floor(p / cellSize);
  let lit = hash2(cell + vec2f(17.0, 3.0));
  if (lit.x > 0.2) {
    return vec2f(0.0);
  }
  let place = hash2(cell + vec2f(91.0, 47.0));
  let side = floor(mix(2.0, 5.99, place.x));
  let origin = cell * cellSize + 6.0 + floor(vec2f(place.y, lit.y) * (cellSize - 12.0 - side));
  if (!(all(p >= origin) && all(p < origin + side))) {
    return vec2f(0.0);
  }
  let alpha = select(select(0.55, 0.4, lit.y < 0.66), 0.25, lit.y < 0.33);
  return vec2f(alpha, place.y);
}

// A blue bank of nebula down left and a violet one down right; `drift` slides the noise sideways.
fn clouds(p: vec2f, size: vec2f, drift: f32) -> vec4f {
  let n = fbmSimplex2d(p / size.y * 1.3 + vec2f(drift, 0.0), 4, 2.0, 0.45) * 0.5 + 0.5;
  let left = 1.0 - smoothstep(0.0, 1.0, length((p - size * vec2f(0.16, 0.72)) / (size * vec2f(0.3, 0.55))));
  let right = 1.0 - smoothstep(0.0, 1.0, length((p - size * vec2f(0.86, 0.62)) / (size * vec2f(0.26, 0.5))));
  let shape = smoothstep(0.35, 0.8, n);
  let blue = left * shape * 0.55;
  let violet = right * shape * 0.5;
  let alpha = clamp(blue + violet, 0.0, 1.0);
  let color = (vec3f(70.0, 110.0, 235.0) / 255.0 * blue + vec3f(150.0, 72.0, 214.0) / 255.0 * violet) / max(alpha, 0.0001);
  return vec4f(color, alpha);
}

// The sky fades up, the nebula rolls in from the side and settles, and the stars glint on one by one.
@fragment fn fs_main(@location(0) uv: vec2f) -> @location(0) vec4f {
  let p = uv * sky.size;
  let alpha = smoothstep(0.0, 0.35, sky.progress);

  var color = gradient(p, sky.size);
  let c = clouds(p, sky.size, (1.0 - easeOut(sky.progress)) * 0.9);
  let cover = c.a * smoothstep(0.1, 0.8, sky.progress);
  color = mix(color, c.rgb, cover);

  let s = star(p);
  let t = clamp((sky.progress - 0.3 - s.y * 0.45) / 0.22, 0.0, 1.0);
  let glint = t * (1.0 + 1.4 * sin(t * 3.14159));
  color = mix(color, vec3f(1.0), clamp(s.x * glint * (1.0 - cover * 0.6), 0.0, 1.0));
  return vec4f(color * alpha, alpha);
}
