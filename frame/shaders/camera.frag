#version 450
// A window zone: the colour camera's picture of the spot the zone covers. For each pixel of the
// zone, its point in the camera's frame is a0 * u + a1 * v + a2 (u right, v down the zone, 0..1),
// projected through the Kannala-Brandt fisheye lens (camera.rs, Lens) to a pixel of the camera
// picture, sampled through the Y'CbCr sampler. Outside the picture: black. The zone's edges fade
// out, so it looks like a hole rather than a screen.
layout(set = 0, binding = 0) uniform sampler2D frame;
layout(push_constant) uniform Push {
    vec4 a0;   // xyz
    vec4 a1;   // xyz
    vec4 a2;   // xyz
    vec4 f;    // fx, fy, cx, cy (pixels)
    vec4 k;    // k1..k4
    vec4 img;  // 1 / image width, 1 / image height, image width, image height (pixels)
    vec4 edge; // fade width across u, across v (0..0.5), opacity
} pc;
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;
void main() {
    vec3 p = pc.a0.xyz * uv.x + pc.a1.xyz * uv.y + pc.a2.xyz;
    vec2 e = min(uv, 1.0 - uv) / max(pc.edge.xy, vec2(1e-4));
    float a = clamp(min(e.x, e.y), 0.0, 1.0) * pc.edge.z;
    a = a * a * (3.0 - 2.0 * a);
    if (p.z <= 1e-4) {
        color = vec4(0.0, 0.0, 0.0, a);
        return;
    }
    float r = length(p.xy);
    float th = atan(r, p.z);
    float t2 = th * th;
    float thd = th * (1.0 + t2 * (pc.k.x + t2 * (pc.k.y + t2 * (pc.k.z + t2 * pc.k.w))));
    vec2 m = r > 1e-9 ? p.xy * (thd / r) : vec2(0.0);
    vec2 px = pc.f.xy * m + pc.f.zw;
    if (px.x < 0.0 || px.y < 0.0 || px.x > pc.img.z - 1.0 || px.y > pc.img.w - 1.0) {
        color = vec4(0.0, 0.0, 0.0, a);
        return;
    }
    color = vec4(texture(frame, (px + 0.5) * pc.img.xy).rgb, a);
}
