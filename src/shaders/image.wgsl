struct Image {
    axes: vec4<f32>,
    offset: vec2<f32>,
    weight: f32,
    source_peak: f32,
    target_peak: f32,
    reference_white: f32,
    pad: vec2<f32>,
    to_gain: mat3x3<f32>,
    from_gain: mat3x3<f32>,
    gain_min: vec4<f32>,
    gain_range: vec4<f32>,
    gain_exponent: vec4<f32>,
    base_offset: vec4<f32>,
    alternate_offset: vec4<f32>,
};

@group(0) @binding(0) var<uniform> image: Image;
@group(0) @binding(1) var gain_map: texture_2d<f32>;
@group(0) @binding(2) var gain_sampler: sampler;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) at: vec2<f32>,
};

@vertex
fn vs(
    @builtin(vertex_index) i: u32,
    @location(0) rect: vec4<f32>,
    @location(1) uv: vec4<f32>,
) -> VsOut {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let at = mix(rect.xy, rect.zw, corner);
    let p = at - 0.5;
    var out: VsOut;
    out.pos = vec4<f32>(image.axes.xy * p.x + image.axes.zw * p.y + image.offset, 0.0, 1.0);
    out.uv = mix(uv.xy, uv.zw, corner);
    out.at = at;
    return out;
}

const HIGHLIGHT_SLOPE: f32 = 0.2;

fn nits_to_pq(nits: f32) -> f32 {
    let y = pow(clamp(nits / 10000.0, 0.0, 1.0), 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y), 78.84375);
}

fn pq_to_nits(e: f32) -> f32 {
    let p = pow(clamp(e, 0.0, 1.0), 1.0 / 78.84375);
    return 10000.0 * pow(max(p - 0.8359375, 0.0) / (18.8515625 - 18.6875 * p), 1.0 / 0.1593017578125);
}

fn tone_map(rgb: vec3<f32>) -> vec3<f32> {
    let peak = max(max(rgb.r, rgb.g), rgb.b);
    if image.source_peak <= image.target_peak || peak <= 0.0 {
        return rgb;
    }
    let source = nits_to_pq(image.source_peak * image.reference_white);
    let limit = nits_to_pq(image.target_peak * image.reference_white) / source;
    let value = min(nits_to_pq(peak * image.reference_white) / source, 1.0);
    let knee = max(1.5 * limit - 0.5, 0.0);
    if value <= knee {
        return rgb;
    }
    let t = (value - knee) / (1.0 - knee);
    let t2 = t * t;
    let t3 = t2 * t;
    let mapped = (2.0 * t3 - 3.0 * t2 + 1.0) * knee
        + (t3 - 2.0 * t2 + t) * (1.0 - knee)
        + (3.0 * t2 - 2.0 * t3) * limit
        + (t3 - t2) * (1.0 - knee) * HIGHLIGHT_SLOPE;
    return rgb * (pq_to_nits(mapped * source) / image.reference_white / peak);
}

fn apply_gain(rgb: vec3<f32>, at: vec2<f32>) -> vec3<f32> {
    let code = clamp(textureSample(gain_map, gain_sampler, at).rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let gain = image.gain_min.rgb + image.gain_range.rgb * pow(code, image.gain_exponent.rgb);
    let base = image.to_gain * rgb + image.base_offset.rgb;
    let boosted = base * exp2(gain * image.weight) - image.alternate_offset.rgb;
    return image.from_gain * boosted;
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    let c = textureSample(tex, samp, in.uv);
    let boosted = apply_gain(c.rgb / max(c.a, 1e-6), in.at);
    let straight = select(boosted, c.rgb / max(c.a, 1e-6), image.weight == 0.0);
    let rgb = tone_map(straight) * c.a;
    let cell = vec2<i32>(floor(in.pos.xy / 12.0));
    let checker = select(0.04, 0.09, ((cell.x + cell.y) & 1) == 0);
    return vec4<f32>(rgb + checker * (1.0 - c.a), 1.0);
}
