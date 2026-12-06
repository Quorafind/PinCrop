cbuffer Params : register(b0) {
    float4 crop_uv;         // u0, v0, u1, v1
    float2 win_size;        // 窗口总像素尺寸 (含阴影边距)
    float  opacity;         // 0.15 .. 1.0
    float  corner_radius;   // 内容圆角半径 (px)
    float4 border_color;    // 默认/状态微边框 straight RGBA
    float  border_width;    // 基础描边宽度 (px)
    float  has_frame;       // 1.0 有有效帧，0.0 等待首帧占位
    float  content_pad;     // 四周透明阴影外扩边距 (px)，关阴影时为 0
    float  shadow_enabled;  // 1.0 开启背景阴影，0.0 关闭
    float4 edge_highlight;  // 悬停高亮边 [left, right, top, bottom] (0.0 或 1.0)
    float  dpi_scale;       // DPI 缩放倍率
    float3 _pad;
};

Texture2D    src_tex  : register(t0);
SamplerState src_samp : register(s0);

struct VsOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

// 全屏大三角形，无需顶点缓冲区
VsOut vs_main(uint id : SV_VertexID) {
    VsOut o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = uv;
    return o;
}

float rounded_box_sdf(float2 p, float2 half_size, float radius) {
    float2 q = abs(p) - (half_size - radius);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

float4 ps_main(VsOut inp) : SV_Target {
    float pad = max(content_pad, 0.0);
    float2 content_size = max(win_size - float2(pad * 2.0, pad * 2.0), float2(1.0, 1.0));
    float2 content_half = content_size * 0.5;
    float2 center = win_size * 0.5;
    float2 p = inp.pos.xy - center;
    float r = min(corner_radius, min(content_half.x, content_half.y));
    float s = max(dpi_scale, 0.75);

    // 1. 背后的柔和双层投影（仅在开启阴影且存在外扩边距时绘制）
    float shadow_a = 0.0;
    if (shadow_enabled > 0.5 && pad > 0.5) {
        float shadow_off_y = 3.5 * s;
        float shadow_dist = rounded_box_sdf(p - float2(0.0, shadow_off_y), content_half, r);
        float sd = max(shadow_dist, 0.0);
        // 紧致接触阴影 + 柔和扩散环境阴影
        float sigma_contact = 3.2 * s;
        float contact = exp(-(sd * sd) / (2.0 * sigma_contact * sigma_contact)) * 0.30;
        float ambient = exp(-sd / (5.2 * s)) * 0.34;
        // 靠窗口外缘平滑衰减到 0，杜绝任何硬截断痕迹
        float edge_dist = min(
            min(inp.pos.x, win_size.x - inp.pos.x),
            min(inp.pos.y, win_size.y - inp.pos.y)
        );
        float boundary_fade = smoothstep(0.0, 4.5 * s, edge_dist);
        shadow_a = saturate(contact + ambient) * boundary_fade * opacity;
    }

    // 2. 内容本体圆角遮罩
    float dist = rounded_box_sdf(p, content_half, r);
    float outer_mask = 1.0 - smoothstep(-0.75, 0.75, dist);

    if (outer_mask <= 0.001) {
        // 位于内容外部，仅输出预乘黑色投影
        return float4(0.0, 0.0, 0.0, shadow_a);
    }

    // 3. 按内容区域归一化坐标采样源纹理
    float2 content_uv = saturate((inp.pos.xy - float2(pad, pad)) / content_size);
    float3 rgb;
    if (has_frame > 0.5) {
        float2 sample_uv = lerp(crop_uv.xy, crop_uv.zw, content_uv);
        rgb = src_tex.Sample(src_samp, sample_uv).rgb;
    } else {
        float g = lerp(0.14, 0.09, content_uv.y);
        rgb = float3(g, g * 1.03, g * 1.10);
    }

    // 4. 基础状态描边
    float inner_mask = 1.0 - smoothstep(-border_width - 0.5, -border_width + 0.5, dist);
    float border_mix = saturate(outer_mask - inner_mask) * border_color.a;
    rgb = lerp(rgb, border_color.rgb, border_mix);

    // 5. 鼠标悬浮边缘高亮（对应被悬停的左/右/上/下边或角发光加粗）
    float any_edge = max(max(edge_highlight.x, edge_highlight.y), max(edge_highlight.z, edge_highlight.w));
    if (any_edge > 0.5) {
        float hi_width = 3.0 * s;
        float hi_ring = saturate(outer_mask - (1.0 - smoothstep(-hi_width - 0.6, -hi_width + 0.4, dist)));
        // 计算每个像素对四条边的归属权重（圆角拐角处平滑过渡）
        float corner_span = r + 6.0 * s;
        float near_left   = 1.0 - smoothstep(0.0, corner_span, p.x + content_half.x);
        float near_right  = 1.0 - smoothstep(0.0, corner_span, content_half.x - p.x);
        float near_top    = 1.0 - smoothstep(0.0, corner_span, p.y + content_half.y);
        float near_bottom = 1.0 - smoothstep(0.0, corner_span, content_half.y - p.y);

        float w_edge = max(
            max(edge_highlight.x * near_left,  edge_highlight.y * near_right),
            max(edge_highlight.z * near_top,   edge_highlight.w * near_bottom)
        );
        // 轻微柔和内发光 + 清晰亮青蓝高亮边
        float glow_band = saturate(outer_mask - (1.0 - smoothstep(-hi_width * 2.4, -hi_width * 0.4, dist)));
        float3 hi_color = float3(0.32, 0.80, 1.0);
        rgb = lerp(rgb, hi_color, saturate(glow_band * w_edge * 0.28 + hi_ring * w_edge * 0.96));
    }

    // 6. 将预乘内容层 Porter-Duff Over 合成到背景投影层之上
    float fg_a = outer_mask * opacity;
    float3 fg_premul = rgb * fg_a;
    float out_a = fg_a + shadow_a * (1.0 - fg_a);
    return float4(fg_premul, out_a);
}
