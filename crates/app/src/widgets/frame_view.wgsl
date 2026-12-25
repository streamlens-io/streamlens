// Draws the video frame: fullscreen-quad sampling planar YUV textures,
// converting to RGB. `transform` maps image space into the widget viewport:
// scale/offset are in normalized device coordinates of the widget bounds.

struct Uniforms {
    // xy: scale, zw: offset (NDC)
    transform: vec4<f32>,
    // x: matrix selector (0 = BT.601, 1 = BT.709, 2 = BT.2020, 3 = RGB)
    // y: weight of the R channel, w: weight of the G channel. 8-bit planes
    //    are R8Unorm (1, 0); deeper planes are RG8Unorm holding the low and
    //    high byte of each little-endian u16 sample (255/max, 65280/max).
    // z: channel mode (0 = color, 1 = Y, 2 = U, 3 = V)
    params: vec4<f32>,
    // Sample range: xy: luma offset and scale, zw: chroma offset and scale
    range: vec4<f32>,
}

@group(0) @binding(0) var y_tex: texture_2d<f32>;
@group(0) @binding(1) var u_tex: texture_2d<f32>;
@group(0) @binding(2) var v_tex: texture_2d<f32>;
@group(0) @binding(3) var samp: sampler;
@group(1) @binding(0) var<uniform> uniforms: Uniforms;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    // Two-triangle quad from vertex index.
    let corner = vec2<f32>(
        f32(index & 1u),
        f32((index >> 1u) & 1u),
    );
    var out: VertexOutput;
    let pos = corner * uniforms.transform.xy + uniforms.transform.zw;
    // corner (0,0) = image top-left; NDC y points up.
    out.position = vec4<f32>(pos.x * 2.0 - 1.0, 1.0 - pos.y * 2.0, 0.0, 1.0);
    out.uv = corner;
    return out;
}

fn yuv_to_rgb(yuv: vec3<f32>, selector: f32) -> vec3<f32> {
    let range = uniforms.range;
    if selector > 2.5 { // G, B, R planes, all with the range of luma
        return (yuv.zxy - range.x) * range.y;
    }
    let yl = (yuv.x - range.x) * range.y;
    let uc = (yuv.y - range.z) * range.w;
    let vc = (yuv.z - range.z) * range.w;
    if selector < 0.5 { // BT.601
        return vec3<f32>(
            yl + 1.402 * vc,
            yl - 0.344136 * uc - 0.714136 * vc,
            yl + 1.772 * uc,
        );
    } else if selector < 1.5 { // BT.709
        return vec3<f32>(
            yl + 1.5748 * vc,
            yl - 0.1873 * uc - 0.4681 * vc,
            yl + 1.8556 * uc,
        );
    }
    // BT.2020
    return vec3<f32>(
        yl + 1.4746 * vc,
        yl - 0.16455 * uc - 0.57135 * vc,
        yl + 1.8814 * uc,
    );
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let weights = uniforms.params.yw;
    let y = dot(textureSample(y_tex, samp, in.uv).rg, weights);
    let u = dot(textureSample(u_tex, samp, in.uv).rg, weights);
    let v = dot(textureSample(v_tex, samp, in.uv).rg, weights);
    let mode = uniforms.params.z;
    if mode > 0.5 && mode < 1.5 {
        return vec4<f32>(y, y, y, 1.0);
    } else if mode < 2.5 && mode > 1.5 {
        return vec4<f32>(u, u, u, 1.0);
    } else if mode > 2.5 {
        return vec4<f32>(v, v, v, 1.0);
    }
    let rgb = yuv_to_rgb(vec3<f32>(y, u, v), uniforms.params.x);
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
