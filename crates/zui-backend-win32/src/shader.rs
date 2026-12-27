use windows::core::PCSTR;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use zui_render::SurfaceError;

/// Built-in HLSL shallow-water / ripple effect template mirroring `ZUI_HLSL`.
pub const ZUI_SHALLOW_WATER_HLSL: &str = r#"
#define ZUI_HLSL 1
cbuffer Params : register(b0) {
    float2 u_resolution;
    float u_time;
    float u_intensity;
};
float4 shaderMain(float4 pos : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET {
    float2 centered = uv - float2(0.5, 0.5);
    float dist = length(centered);
    float wave = sin(dist * 24.0 - u_time * 6.0) * exp(-dist * 4.0) * u_intensity;
    return float4(0.22 + wave, 0.74 + wave, 0.97, saturate(0.35 + abs(wave)));
}
"#;

/// Compiles a ZUI HLSL pixel shader (`ps_5_0`) into DXBC bytecode using `D3DCompile`.
pub fn compile_hlsl_pixel_shader(source: &str, entry_point: &str) -> Result<Vec<u8>, SurfaceError> {
    let entry_c = std::ffi::CString::new(entry_point)
        .map_err(|e| SurfaceError::Backend(format!("Invalid shader entry point: {e}")))?;
    let target_c = std::ffi::CString::new("ps_5_0").unwrap();

    unsafe {
        let mut code_blob: Option<ID3DBlob> = None;
        let mut err_blob: Option<ID3DBlob> = None;
        let res = D3DCompile(
            source.as_ptr() as *const std::ffi::c_void,
            source.len(),
            None,
            None,
            None,
            PCSTR(entry_c.as_ptr() as *const u8),
            PCSTR(target_c.as_ptr() as *const u8),
            0,
            0,
            &mut code_blob,
            Some(&mut err_blob),
        );

        if let Err(e) = res {
            let detail = err_blob
                .as_ref()
                .and_then(|b| {
                    let ptr = b.GetBufferPointer() as *const u8;
                    let len = b.GetBufferSize();
                    if ptr.is_null() || len == 0 {
                        None
                    } else {
                        let slice = std::slice::from_raw_parts(ptr, len);
                        Some(
                            String::from_utf8_lossy(slice)
                                .trim_end_matches('\0')
                                .to_owned(),
                        )
                    }
                })
                .unwrap_or_else(|| e.to_string());
            return Err(SurfaceError::Backend(format!("HLSL compile error: {detail}")));
        }

        let blob = code_blob
            .ok_or_else(|| SurfaceError::Backend("D3DCompile returned null bytecode".into()))?;
        let ptr = blob.GetBufferPointer() as *const u8;
        let len = blob.GetBufferSize();
        if ptr.is_null() || len == 0 {
            return Err(SurfaceError::Backend("D3DCompile returned empty bytecode".into()));
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        Ok(slice.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_builtin_zui_hlsl_shader() {
        let bytecode = compile_hlsl_pixel_shader(ZUI_SHALLOW_WATER_HLSL, "shaderMain").unwrap();
        assert!(bytecode.len() > 64);
    }
}
