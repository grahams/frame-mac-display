#version 450
// Samples the decoded NV12 frame through an immutable Y'CbCr-conversion sampler (BT.709,
// narrow range), so the result is already gamma-encoded RGB.
layout(set = 0, binding = 0) uniform sampler2D frame;
layout(push_constant) uniform Push {
    vec2 uv_scale; // visible size / coded size (e.g. 1080/1088)
} pc;
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;
void main() {
    color = vec4(texture(frame, uv * pc.uv_scale).rgb, 1.0);
}
