cbuffer Ink : register(b0) {
    float4 motion;
    float4 surface;
    float4 primary;
    float4 accent;
};

struct Vertex {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};

Vertex fullscreen(uint id : SV_VertexID) {
    Vertex output;
    output.uv = float2((id << 1) & 2, id & 2);
    output.position = float4(output.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return output;
}

float2 position(float2 uv) {
    return (uv - 0.5) * float2(motion.y, 1.0);
}

float4 topographic(Vertex input) : SV_Target {
    float2 p = position(input.uv);
    float t = motion.x * 0.24;
    float field = length(p + 0.12 * float2(cos(t), sin(t))) * 9.0;
    field += sin(p.x * 9.0 + t) * 0.45 + sin(p.y * 9.0 - t) * 0.32;
    float contours = 1.0 - smoothstep(0.012, 0.041, abs(frac(field) - 0.5));
    float indexLine = 1.0 - smoothstep(0.013, 0.045, abs(frac(field * 0.25) - 0.5));
    float3 ink = lerp(surface.rgb, primary.rgb, contours * 0.14);
    return float4(lerp(ink, accent.rgb, indexLine * 0.25), 1);
}

float4 ink_embers(Vertex input) : SV_Target {
    float2 p = position(input.uv);
    p.y += motion.x * 0.052;
    float2 cells = p * 18.0;
    float2 cell = floor(cells);
    float hash = frac(sin(dot(cell, float2(13.7, 61.9))) * 41221.52);
    float2 center = 0.18 + 0.64 * float2(hash, frac(hash * 13.47));
    float distanceToEmber = length(frac(cells) - center);
    float intensity = (1.0 - smoothstep(0.01, 0.14, distanceToEmber)) * step(0.59, hash);
    intensity *= (0.4 + 0.6 * input.uv.y) * (0.7 + 0.3 * sin(motion.x + hash * 24.0));
    return float4(lerp(surface.rgb, accent.rgb, intensity * 0.49), 1);
}

float4 audio_waves(Vertex input) : SV_Target {
    float2 p = position(input.uv);
    float level = motion.z;
    float3 color = surface.rgb;
    [unroll]
    for (int i = 0; i < 5; ++i) {
        float offset = (i - 2.0) * 0.036;
        float wave = sin(p.x * 7.1 + i * 0.51 + motion.x * 0.58) *
            (0.018 + level * 0.13);
        float edge = 1.0 - smoothstep(0.001, 0.004, abs(p.y - wave - offset));
        float3 lineColor = i == 2 ? accent.rgb : primary.rgb;
        color = lerp(color, lineColor, edge * (0.13 + level * 0.38));
    }
    return float4(color, 1);
}
