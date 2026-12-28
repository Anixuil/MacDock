
cbuffer C : register(b0) {
    float2 size; float alpha; float radius;
    float2 win; float sigma; float shadow;
    float drop; float2 windowOrigin; float drawMode;
};
struct V { float2 pos : POSITION; float2 uv : TEXCOORD; };
struct P { float4 pos : SV_POSITION; float2 uv : TEXCOORD; };
P vs(V v) {
    P o;
    o.pos = float4(v.pos.x / size.x * 2.0 - 1.0, 1.0 - v.pos.y / size.y * 2.0, 0.0, 1.0);
    o.uv = v.uv;
    return o;
}
Texture2D tex : register(t0);
SamplerState smp : register(s0);
float box(float2 p, float2 half_, float r) {
    float2 q = abs(p) - half_ + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
float4 ps(P p) : SV_TARGET {
    // A transient restore background always covers exactly its own physical pixels.
    if (drawMode < 0.0) {
        int2 pixel = int2(p.pos.xy - windowOrigin);
        return float4(tex.Load(int3(pixel, 0)).rgb, 1.0);
    }
    float2 half_ = win * 0.5;
    // The reveal pass removes both layers only where the warped and real windows coincide.
    if (drawMode > 1.5) {
        float2 sourcePx = p.uv * win;
        float2 screenPx = p.pos.xy - windowOrigin;
        float warpedEdge = box(sourcePx - half_, half_, radius);
        float realEdge = box(screenPx - half_, half_, radius);
        float coverage = saturate(-2.0 * max(warpedEdge, realEdge));
        float2 delta = sourcePx - screenPx;
        float limit = sigma * sigma;
        float aligned = 1.0 - smoothstep(0.16 * limit, limit, dot(delta, delta));
        float mask = alpha * coverage * aligned * tex.Sample(smp, saturate(p.uv)).a;
        return float4(0.0, 0.0, 0.0, mask);
    }
    // At either handoff use the same pixel centres as the unwarped window.
    float2 px = drawMode > 0.0 ? p.pos.xy - windowOrigin : p.uv * win;
    float d = box(px - half_, half_, radius);
    float inside = saturate(0.5 - d / max(fwidth(d), 1e-4));
    float2 uv = drawMode > 0.0 ? px / win : p.uv;
    float4 image = tex.Sample(smp, saturate(uv));
    float sh = 0.0;
    if (shadow > 0.0) {
        float ds = box(px - half_ - float2(0.0, drop), half_, radius);
        sh = shadow * (0.5 - 0.5 * tanh(0.8 * ds / sigma)); // a blurred edge, about erfc
    }
    // The snapshot is premultiplied BGRA. Do not make transparent pixels opaque.
    return (image * inside + float4(0.0, 0.0, 0.0, (1.0 - inside) * sh)) * alpha;
}
