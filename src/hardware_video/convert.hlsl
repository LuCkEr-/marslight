// Turns one decoded NV12 or P010 picture into the sRGB pixels GPUI composites.
// Compiled when the first Windows hardware decoder opens; see d3d11.rs.

Texture2D<float> luma : register(t0);
Texture2D<float2> chroma : register(t1);
SamplerState linear_clamp : register(s0);

cbuffer Conversion : register(b0) {
    float4 red;
    float4 green;
    float4 blue;
    // Display aperture inside the coded picture, in luma pixels.
    float2 origin;
    float2 extent;
    float2 chroma_texel;
    uint tone_map;
    uint padding;
};

// Rec. 2408 reference white: the level SDR content sits at in an HDR signal.
static const float REFERENCE_WHITE_NITS = 203.0;
// Signals below this stay untouched. Everything up to the mastering peak is
// squeezed into the rest, so highlights keep detail instead of clipping.
static const float KNEE = 0.75;
static const float PEAK = 1000.0 / REFERENCE_WHITE_NITS;

static const float3x3 BT2020_TO_BT709 = {
     1.660491, -0.587641, -0.072850,
    -0.124550,  1.132900, -0.008349,
    -0.018151, -0.100579,  1.118730,
};

float4 vertex(uint id : SV_VertexID) : SV_Position {
    // One clockwise triangle that covers the whole target.
    return float4(id == 1 ? 3.0 : -1.0, id == 2 ? -3.0 : 1.0, 0.0, 1.0);
}

float3 pq_to_nits(float3 signal) {
    float3 power = pow(saturate(signal), 1.0 / 78.84375);
    float3 linear_light = max(power - 0.8359375, 0.0) / (18.8515625 - 18.6875 * power);
    return 10000.0 * pow(linear_light, 1.0 / 0.1593017578125);
}

float3 to_srgb(float3 linear_light) {
    float3 low = linear_light * 12.92;
    float3 high = 1.055 * pow(max(linear_light, 0.0031308), 1.0 / 2.4) - 0.055;
    return linear_light <= 0.0031308 ? low : high;
}

float3 roll_off(float3 color) {
    // Scale all channels by the brightest one, which keeps the hue.
    float brightest = max(color.r, max(color.g, color.b));
    if (brightest <= KNEE) {
        return color;
    }
    float range = 1.0 - KNEE;
    float over = (min(brightest, PEAK) - KNEE) / range;
    float limit = (PEAK - KNEE) / range;
    float mapped = KNEE + range * over * (1.0 + over / (limit * limit)) / (1.0 + over);
    return color * (mapped / brightest);
}

float4 pixel(float4 position : SV_Position) : SV_Target {
    float2 at = origin + position.xy;
    // GameStream hosts site chroma on the left of each luma pair. Stay half a
    // texel inside the aperture, since the padding behind it is undefined.
    float2 site = clamp(at * 0.5 + float2(0.25, 0.0), origin * 0.5 + 0.5, (origin + extent) * 0.5 - 0.5);
    float4 signal = float4(
        luma.Load(int3(at, 0)),
        chroma.SampleLevel(linear_clamp, site * chroma_texel, 0),
        1.0);
    float3 color = saturate(float3(dot(red, signal), dot(green, signal), dot(blue, signal)));

    if (tone_map != 0) {
        float3 nits = mul(BT2020_TO_BT709, pq_to_nits(color));
        color = to_srgb(roll_off(max(nits / REFERENCE_WHITE_NITS, 0.0)));
    }
    return float4(color, 1.0);
}
