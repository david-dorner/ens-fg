// The game's composite constants and its colour encoding (fg/nr.rs). The scene image is sRGB encoded
// and goes on above 1 (1 = paper white), except with flag 4: then it is linear.
layout(set = 0, binding = 0) uniform Constants {
    int primaries;      // 1 = BT.2020
    int transfer;
    float paperWhite;
    float clampFactor;
    uvec2 targetSize;
    vec2 invTargetSize;
    uint flags;
} c;

vec3 decode(vec3 v) { return mix(v / 12.92, pow((max(v, 0.0) + 0.055) / 1.055, vec3(2.4)), greaterThan(v, vec3(0.04045))); }
vec3 encode(vec3 v) { return mix(v * 12.92, 1.055 * pow(max(v, 0.0), vec3(1.0 / 2.4)) - 0.055, greaterThan(v, vec3(0.0031308))); }

const mat3 TO_709 = mat3(1.660491, -0.124550, -0.018151, -0.587641, 1.132900, -0.100579, -0.072850, -0.008349, 1.118730);
const mat3 TO_2020 = mat3(0.627404, 0.069097, 0.016391, 0.329283, 0.919540, 0.088013, 0.043313, 0.011362, 0.895595);

// linear BT.709, 1 = paper white
vec3 scene_linear(vec3 v) {
    v = max((c.flags & 4u) != 0u ? v : decode(v), 0.0);
    return c.primaries == 1 ? max(TO_709 * v, 0.0) : v;
}

// Highlights rolled off into 0..1 by the brightest channel, so the hue stays: above KNEE the value
// comes ever closer to 1.
const float KNEE = 0.7;
float rolled(float m) {
    if (m <= KNEE) return m;
    float x = (m - KNEE) / (1.0 - KNEE);
    return KNEE + (1.0 - KNEE) * x / (1.0 + x);
}
float peak(vec3 v) { return max(v.r, max(v.g, v.b)); }
