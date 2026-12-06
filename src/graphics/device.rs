//! 共享 GPU 图形上下文：D3D11 / DXGI / WinRT Direct3D / DirectComposition / Direct2D / DirectWrite。

use windows::{
    Graphics::DirectX::Direct3D11::IDirect3DDevice,
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct2D::{
                D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                D2D1CreateFactory, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
            },
            Direct3D::{
                D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
                Fxc::D3DCompile, ID3DBlob,
            },
            Direct3D11::{
                D3D11_BIND_CONSTANT_BUFFER, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER,
                D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_TEXTURE_ADDRESS_CLAMP,
                D3D11_USAGE_DYNAMIC, D3D11CreateDevice, ID3D11Buffer, ID3D11Device,
                ID3D11DeviceContext, ID3D11Multithread, ID3D11PixelShader, ID3D11SamplerState,
                ID3D11VertexShader,
            },
            DirectComposition::{DCompositionCreateDevice, IDCompositionDevice},
            DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory},
            Dxgi::{IDXGIAdapter, IDXGIDevice, IDXGIFactory2},
        },
        System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice,
    },
    core::{Error, Interface, Result, s},
};

const SHADER_SOURCE: &str = include_str!("shader.hlsl");

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ShaderParams {
    pub crop_uv: [f32; 4],
    pub win_size: [f32; 2],
    pub opacity: f32,
    pub corner_radius: f32,
    pub border_color: [f32; 4],
    pub border_width: f32,
    pub has_frame: f32,
    pub content_pad: f32,
    pub shadow_enabled: f32,
    pub edge_highlight: [f32; 4],
    pub dpi_scale: f32,
    pub _pad: [f32; 3],
}

const _: () = assert!(std::mem::size_of::<ShaderParams>() % 16 == 0);

pub struct GraphicsDevice {
    pub d3d_device: ID3D11Device,
    pub d3d_context: ID3D11DeviceContext,
    _dxgi_device: IDXGIDevice,
    pub dxgi_factory: IDXGIFactory2,
    pub winrt_device: IDirect3DDevice,
    pub dcomp_device: IDCompositionDevice,
    pub d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    pub d2d_context: ID2D1DeviceContext,
    pub dwrite_factory: IDWriteFactory,
    pub vs: ID3D11VertexShader,
    pub ps: ID3D11PixelShader,
    pub sampler: ID3D11SamplerState,
    pub cbuffer: ID3D11Buffer,
}

impl GraphicsDevice {
    pub fn new() -> Result<Self> {
        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut d3d_device = None;
        let mut d3d_context = None;

        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                Some(&mut d3d_context),
            )?;
        }

        let d3d_device = d3d_device.ok_or_else(Error::from_thread)?;
        let d3d_context = d3d_context.ok_or_else(Error::from_thread)?;

        // 允许 WGC FreeThreaded 采集线程与主渲染线程安全共享 D3D11 设备
        if let Ok(mt) = d3d_device.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }

        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        let dxgi_adapter: IDXGIAdapter = unsafe { dxgi_device.GetAdapter()? };
        let dxgi_factory: IDXGIFactory2 = unsafe { dxgi_adapter.GetParent()? };

        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)? };
        let winrt_device: IDirect3DDevice = inspectable.cast()?;

        let dcomp_device: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_device)? };

        let d2d_factory: ID2D1Factory1 =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let d2d_device: ID2D1Device = unsafe { d2d_factory.CreateDevice(&dxgi_device)? };
        let d2d_context: ID2D1DeviceContext =
            unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)? };
        // 强制 Direct2D 使用 96 DPI (1 DIP = 1 物理像素)，杜绝高分屏缩放下选框与坐标错位
        unsafe {
            d2d_context.SetDpi(96.0, 96.0);
        }

        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

        let vs_blob = compile_shader("vs_main\0", "vs_5_0\0")?;
        let ps_blob = compile_shader("ps_main\0", "ps_5_0\0")?;

        let mut vs = None;
        let mut ps = None;
        unsafe {
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            d3d_device.CreateVertexShader(vs_bytes, None, Some(&mut vs))?;

            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );
            d3d_device.CreatePixelShader(ps_bytes, None, Some(&mut ps))?;
        }
        let vs = vs.ok_or_else(Error::from_thread)?;
        let ps = ps.ok_or_else(Error::from_thread)?;

        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        unsafe {
            d3d_device.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
        }
        let sampler = sampler.ok_or_else(Error::from_thread)?;

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<ShaderParams>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let mut cbuffer = None;
        unsafe {
            d3d_device.CreateBuffer(&cb_desc, None, Some(&mut cbuffer))?;
        }
        let cbuffer = cbuffer.ok_or_else(Error::from_thread)?;

        Ok(Self {
            d3d_device,
            d3d_context,
            _dxgi_device: dxgi_device,
            dxgi_factory,
            winrt_device,
            dcomp_device,
            d2d_factory,
            _d2d_device: d2d_device,
            d2d_context,
            dwrite_factory,
            vs,
            ps,
            sampler,
            cbuffer,
        })
    }
}

fn compile_shader(entry: &str, target: &str) -> Result<ID3DBlob> {
    let mut code = None;
    let mut err_blob = None;
    let hr = unsafe {
        D3DCompile(
            SHADER_SOURCE.as_ptr() as *const _,
            SHADER_SOURCE.len(),
            s!("shader.hlsl"),
            None,
            None,
            windows::core::PCSTR(entry.as_ptr()),
            windows::core::PCSTR(target.as_ptr()),
            0,
            0,
            &mut code,
            Some(&mut err_blob),
        )
    };
    if let Err(e) = hr {
        if let Some(blob) = err_blob {
            let msg = unsafe {
                let ptr = blob.GetBufferPointer() as *const u8;
                let len = blob.GetBufferSize();
                String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
            };
            eprintln!("[WinFloat] HLSL compile error ({entry}): {msg}");
        }
        return Err(e);
    }
    code.ok_or_else(Error::from_thread)
}
