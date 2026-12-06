// Exercise the exported callbacks and inspect the same frame that present encodes.
#![allow(unused_imports, unused_macros, dead_code)]
#[link(name = "sdl_window", kind = "static")]
#[cfg_attr(not(target_os = "macos"), link(name = "SDL2"))]
unsafe extern "C" {}
include!("../src/lib.rs");

const MENU_SHADERS: &[u8] = b"
    menu_button_trans { { map $WHITEIMAGE blendfunc alphaadd alphagen constant 0.0 } }
    menu_button_glow  { { map $whiteimage blendfunc alphaadd alphagen constant 0.2 } }
    fan {
        { animMap 2 $whiteimage gray.tga
          rgbGen wave sin .5 .5 0 1 }
    }
    layered {
        { map $whiteimage blendfunc alphaadd alphagen constant 0.1 }
        { map $whiteimage blendfunc alphaadd alphagen constant 0.2 }
        { map $whiteimage blendfunc add alphagen constant 0.01 alphafunc GT0 }
        { map $whiteimage blendfunc add alphagen constant 1 alphafunc LT128 }
        { map $whiteimage blendfunc add alphagen constant 0.5 alphafunc GE128 }
    }
    effect {
        { animMapOnce 2 $whiteimage gray.tga
        }
    }
    foliage_ui {
        { map gray.tga alphagen constant 0.5 alphafunc GE_FOLIAGE1 blendfunc GL_ONE GL_ONE_MINUS_SRC_ALPHA }
        { map $whiteimage alphagen constant 0.5 alphafunc GE_FOLIAGE2 blendfunc add }
    }
    tinted_ge128 {
        { map $whiteimage blendfunc blend rgbgen global alphagen global alphafunc GE128 }
    }
";
unsafe extern "C" fn list_shaders(
    _: *const c_char,
    _: *const c_char,
    count: *mut i32,
) -> *mut *mut c_char {
    static mut NAME: *mut c_char = c"menu.shader".as_ptr().cast_mut();
    unsafe { count.write(1) };
    &raw mut NAME
}
unsafe extern "C" fn read_shader(
    name: *const c_char,
    buf: *mut *mut std::ffi::c_void,
) -> std::ffi::c_long {
    // Uncompressed 1x1, 24-bit TGA with a single gray pixel.
    const GRAY: &[u8] = &[
        0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 24, 0, 64, 64, 64,
    ];
    let data = match unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes() {
        b"scripts/menu.shader" => MENU_SHADERS,
        b"gray.tga" => GRAY,
        _ => return -1,
    };
    if !buf.is_null() {
        unsafe { buf.write(data.as_ptr().cast_mut().cast()) };
    }
    data.len() as _
}
unsafe extern "C" fn free_static_file(_: *mut std::ffi::c_void) {}
unsafe extern "C" fn free_static_list(_: *mut *mut c_char) {}

fn main() {
    if std::env::var("MOHAA_TEST_METAL").as_deref() != Ok("1") {
        eprintln!("ordered frame readback requires MOHAA_TEST_METAL=1");
        return;
    }
    for enhanced in [false, true] {
        run_windowed(enhanced);
    }
}

// The native SDL harness runs on one thread. The engine normally owns these
// stable cvar addresses and updates their values between frames.
static mut GAMMA: cvar_t = unsafe { std::mem::zeroed() };
static mut MSAA: cvar_t = unsafe { std::mem::zeroed() };
static mut AF: cvar_t = unsafe { std::mem::zeroed() };
static mut BLOOM: cvar_t = unsafe { std::mem::zeroed() };
static mut SHARP: cvar_t = unsafe { std::mem::zeroed() };

fn run_windowed(enhanced: bool) {
    unsafe {
        GAMMA.value = 1.;
        MSAA.integer = if enhanced { 4 } else { 0 };
        AF.integer = if enhanced { 16 } else { 1 };
        BLOOM.value = if enhanced { 0.25 } else { 0. };
        SHARP.value = if enhanced { 0.35 } else { 0. };
    }
    thread_local! { static SCREENSHOT: Cell<Option<unsafe extern "C" fn()>> = const { Cell::new(None) }; }
    unsafe extern "C" fn register(name: *const c_char, f: Option<unsafe extern "C" fn()>) {
        if unsafe { std::ffi::CStr::from_ptr(name) } == c"screenshot" {
            SCREENSHOT.set(f);
        }
    }
    unsafe extern "C" fn arg(i: i32) -> *mut c_char {
        if i == 1 {
            c"hidden".as_ptr().cast_mut()
        } else {
            c"".as_ptr().cast_mut()
        }
    }
    unsafe extern "C" fn setting(name: *const c_char, _: *const c_char, _: i32) -> *mut cvar_t {
        static mut CVAR: cvar_t = unsafe { std::mem::zeroed() };
        static mut FIRST: cvar_t = unsafe { std::mem::zeroed() };
        static mut SECOND: cvar_t = unsafe { std::mem::zeroed() };
        match unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes() {
            b"r_gamma" => &raw mut GAMMA,
            b"r_wgpu_msaa" => &raw mut MSAA,
            b"r_wgpu_anisotropy" => &raw mut AF,
            b"r_wgpu_sharpen" => &raw mut SHARP,
            b"r_wgpu_bloom" => &raw mut BLOOM,
            b"r_alpha_foliage1" => {
                unsafe { FIRST.value = 0.25 };
                &raw mut FIRST
            }
            b"r_alpha_foliage2" => {
                unsafe { SECOND.value = 0.75 };
                &raw mut SECOND
            }
            _ => &raw mut CVAR,
        }
    }
    let mut ri: RefImport = unsafe { std::mem::zeroed() };
    ri.Cmd_AddCommand = Some(register);
    ri.Cmd_Argv = Some(arg);
    ri.Cvar_Get = Some(setting);
    ri.FS_ReadFile = Some(read_shader);
    ri.FS_ListFiles = Some(list_shaders);
    ri.FS_FreeFile = Some(free_static_file);
    ri.FS_FreeFileList = Some(free_static_list);
    let api = unsafe { GetRefAPI(14, &mut ri).as_ref() }.expect("windowed renderer");
    let mut config = unsafe { std::mem::zeroed() };
    unsafe {
        api.BeginRegistration.unwrap()(&mut config);
        let (w, h) = (config.vidWidth, config.vidHeight);
        assert!(w > 0 && h > 0);
        with(|r| r.ui.visible = false);
        SCREENSHOT.get().unwrap()();
        with(|r| assert!(r.ui.captures.is_empty()));
        let model = api.RegisterModel.unwrap()(c"$whiteimage.spr".as_ptr());
        assert!(model > 0);
        assert_eq!(
            model,
            api.RegisterModel.unwrap()(c"$whiteimage.SPR".as_ptr())
        );
        let mut rd: refdef_t = std::mem::zeroed();
        rd.width = w;
        rd.height = h;
        rd.fov_x = 90.;
        rd.fov_y = 90.;
        rd.rdflags = 1;
        rd.viewaxis = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        api.BeginFrame.unwrap()(0);
        api.SetColor.unwrap()([1., 0., 1., 1.].as_ptr());
        api.DrawBox.unwrap()(0., 0., w as f32, h as f32);
        let mut sprite: refEntity_t = std::mem::zeroed();
        sprite.hModel = model;
        sprite.origin = [4., 0., 0.];
        sprite.scale = 4.;
        sprite.shaderRGBA = [0, 255, 0, 255];
        api.AddRefSpriteToScene.unwrap()(&sprite);
        api.RenderScene.unwrap()(&rd);
        api.SetColor.unwrap()([1.; 4].as_ptr());
        api.DrawBox.unwrap()(w as f32 / 2., 0., w as f32 / 2., h as f32);
        with(|r| {
            check_pixels(
                &mut r.ui,
                &[1, 3, 5],
                &[255, 0, 255, 255, 0, 255, 0, 255, 255, 255, 255, 255],
            )
        });
        for enabled in [false, true] {
            api.BeginFrame.unwrap()(0);
            api.SetColor.unwrap()([1., 0., 1., 1.].as_ptr());
            api.DrawBox.unwrap()(0., 0., w as f32, h as f32);
            with(|r| push_shadow_scene(&mut r.ui, enabled));
            api.SetColor.unwrap()([1.; 4].as_ptr());
            api.DrawBox.unwrap()(w as f32 * 0.75, 0., w as f32 * 0.25, h as f32);
            let red = if enabled { 54 } else { 128 };
            with(|r| {
                check_pixels(
                    &mut r.ui,
                    &[1, 3, 5, 7],
                    &[
                        255, 0, 255, 255, red, 0, 0, 255, 0, 100, 0, 255, 255, 255, 255, 255,
                    ],
                )
            });
        }
        let effect = api.RegisterShaderNoMip.unwrap()(c"effect".as_ptr());
        assert!(effect > 0);
        let mut rear = sprite;
        rear.customShader = effect;
        rear.origin[0] = 8.;
        rear.shaderRGBA = [255, 0, 0, 255];
        rear.shaderTime = 10.;
        rear.reType = refEntityType_t_RT_SPRITE;
        rear.radius = 4.;
        for entity_quad in [false, true] {
            for (time, flags, expected) in [
                (10_000, 0, [0, 255, 0, 255]),
                (10_000, RF_DEPTHHACK, [255, 0, 0, 255]),
                (10_500, RF_DEPTHHACK, [64, 0, 0, 255]),
            ] {
                api.BeginFrame.unwrap()(0);
                rd.time = time;
                rear.renderfx = flags as i32;
                api.AddRefSpriteToScene.unwrap()(&sprite);
                if entity_quad {
                    api.AddRefEntityToScene.unwrap()(&rear, ENTITYNUM_NONE as i32);
                } else {
                    api.AddRefSpriteToScene.unwrap()(&rear);
                }
                api.RenderScene.unwrap()(&rd);
                with(|r| check_pixels(&mut r.ui, &[4], &expected));
            }
        }
        api.BeginFrame.unwrap()(0);
        let foliage = api.RegisterShaderNoMip.unwrap()(c"foliage_ui".as_ptr());
        api.SetColor.unwrap()([0., 1., 0., 1.].as_ptr());
        api.DrawBox.unwrap()(0., 0., w as f32, h as f32);
        api.DrawStretchPic.unwrap()(0., 0., w as f32, h as f32, 0., 0., 1., 1., foliage);
        with(|r| check_pixels(&mut r.ui, &[4], &[64, 192, 64, 255]));
        api.BeginFrame.unwrap()(0);
        api.SetColor.unwrap()([32. / 255., 32. / 255., 32. / 255., 1.].as_ptr());
        api.DrawBox.unwrap()(0., 0., w as f32, h as f32);
        // Constant/identity stages must ignore the current UI tint.
        api.SetColor.unwrap()([0.; 4].as_ptr());
        let quarter = w as f32 / 4.;
        for (i, name) in [c"menu_button_trans", c"menu_button_glow", c"layered"]
            .into_iter()
            .enumerate()
        {
            let handle = api.RegisterShaderNoMip.unwrap()(name.as_ptr());
            assert!(handle > 0);
            with(|r| {
                assert!(
                    r.ui.stages[&handle]
                        .iter()
                        .all(|stage| stage.handles == [0])
                )
            });
            api.DrawStretchPic.unwrap()(
                (i + 1) as f32 * quarter,
                0.,
                quarter,
                h as f32,
                0.,
                0.,
                1.,
                1.,
                handle,
            );
        }
        with(|r| {
            check_pixels(
                &mut r.ui,
                &[1, 3, 5, 7],
                &[
                    32, 32, 32, 255, 32, 32, 32, 255, 83, 83, 83, 255, 108, 108, 108, 255,
                ],
            )
        });
        println!(
            "Verified ordered frame, unchanged menu background, +51 glow and layered alpha tests"
        );
        let fan = api.RegisterShaderNoMip.unwrap()(c"fan".as_ptr());
        assert!(fan > 0);
        for (seconds, expected) in [(0.25, 254), (0.5, 32), (0.75, 0), (1.25, 254)] {
            with(|r| r.ui.begin_at(seconds));
            api.DrawTilePic.unwrap()(0., 0., w as f32, h as f32, fan);
            with(|r| check_pixels(&mut r.ui, &[3], &[expected, expected, expected, 255]));
        }
        println!("Verified waveform modulation and animated texture selection at four frame times");
        let tinted = api.RegisterShaderNoMip.unwrap()(c"tinted_ge128".as_ptr());
        assert!(tinted > 0);
        api.BeginFrame.unwrap()(0);
        api.SetColor.unwrap()([0.5, 0.25, 0., 1.].as_ptr());
        api.DrawStretchPic.unwrap()(0., 0., w as f32, h as f32, 0., 0., 1., 1., tinted);
        with(|r| check_pixels(&mut r.ui, &[3], &[127, 63, 0, 255]));
        println!("Verified global tint and positive GE128 alpha test");
        for (gamma, expected) in [(0.5, 16u8), (1., 64), (2., 128)] {
            GAMMA.value = gamma;
            api.BeginFrame.unwrap()(0);
            api.SetColor.unwrap()([64. / 255., 64. / 255., 64. / 255., 1.].as_ptr());
            api.DrawBox.unwrap()(0., 0., w as f32, h as f32);
            with(|r| check_pixels(&mut r.ui, &[4], &[expected, expected, expected, 255]));
        }
        api.Shutdown.unwrap()(1);

        if !enhanced {
            // A client retaining the exports can also restart via BeginRegistration.
            config = std::mem::zeroed();
            api.BeginRegistration.unwrap()(&mut config);
            assert_eq!(config.isFullscreen, 0);
            assert_eq!((config.vidWidth, config.vidHeight), (w, h));
            api.Shutdown.unwrap()(1);
            return;
        }
        if std::env::var("MOHAA_TEST_WINDOWED_ONLY").as_deref() == Ok("1")
            || env_enabled("MOHAA_HEADLESS")
        {
            return;
        }
        // Exercise the initial desktop fullscreen mode with the renderer defaults.
        ri.Cvar_Get = None;
        let api = GetRefAPI(14, &mut ri)
            .as_ref()
            .expect("fullscreen renderer");
        api.BeginRegistration.unwrap()(&mut config);
        assert_ne!(config.isFullscreen, 0);
        let (w, h) = (config.vidWidth, config.vidHeight);
        assert!(w > 0 && h > 0);
        api.BeginFrame.unwrap()(0);
        api.DrawBox.unwrap()(0., 0., w as f32, h as f32);
        with(|r| {
            let [dw, dh] = r.ui.gpu.drawable();
            let scale_x = f64::from(dw) / f64::from(w);
            let scale_y = f64::from(dh) / f64::from(h);
            assert!((scale_x - scale_y).abs() <= 1. / f64::from(w.min(h)));
            check_pixels(&mut r.ui, &[0, 7], &[255; 8]);
            println!("Desktop fullscreen: {w}x{h} logical, {dw}x{dh} drawable");
        });
        api.Shutdown.unwrap()(1);
    }
}

// A red world receiver, green depth-hacked viewmodel and an offscreen sun blocker.
fn push_shadow_scene(ui: &mut renderer::Ui, enabled: bool) {
    use world_gpu::{Draw, Layer, Mesh, RtResources, Scene, Uniform};
    let d = &ui.gpu.device;
    let [width, height] = ui.gpu.drawable();
    let mut vs = Vec::new();
    let mut draws = Vec::new();
    for (x, z, color, layer) in [
        (-1., 0.4, [128, 0, 0, 255], Layer::World),
        (0., 0.8, [0, 100, 0, 255], Layer::Viewmodel),
    ] {
        let start = vs.len() as u32;
        for [vx, vy] in [[x, -1.], [1., -1.], [1., 1.], [x, -1.], [1., 1.], [x, 1.]] {
            vs.push(world::Vertex {
                xyz: [vx, vy, z],
                color,
                ..Default::default()
            });
        }
        let white = &ui.texture(0).group.world;
        draws.push(Draw {
            layer,
            indices: start..start + 6,
            source: world_gpu::DrawSource::World,
            instance_range: None,
            cull: assets::CullMode::None,
            polygon_offset: false,
            diffuse: white.clone(),
            lightmap: white.clone(),
            blend: assets::Blend::OPAQUE,
            alpha: assets::AlphaTest::None,
            rt_mat: [0.; 4],
            uv_row0: world_gpu::DrawInstance::IDENTITY_UV_ROW0,
            uv_row1: world_gpu::DrawInstance::IDENTITY_UV_ROW1,
            tc_gen: assets::TcGen::Base,
        });
    }
    let blocker =
        rt_bvh::triangle([-20., -20., 4.], [20., -20., 4.], [0., 20., 4.], [1.; 3], 0).unwrap();
    let bvh = rt_bvh::Bvh::build(vec![blocker]);
    let rt = RtResources::new(
        d,
        &ui.gpu.queue,
        &ui.gpu.world.rt_layout,
        bvh,
        rt_bvh::build_sky_environment(None, &[None; 6], [0.; 3]),
    )
    .unwrap();
    let scene = Scene {
        world: Mesh::new(d, &vs, &(0..12).collect::<Vec<_>>()),
        dynamic: None,
        dynamic_vertices: Vec::new(),
        dynamic_indices: Vec::new(),
        draws,
        instances: Vec::new(),
        bones: Vec::new(),
        entity_lights: Vec::new(),
        prop_colors: None,
        portal_background: false,
        clear_stencil: true,
        viewport: [width / 4, 0, width / 2, height],
        uniforms: Uniform {
            matrix: std::array::from_fn(|r| std::array::from_fn(|c| f32::from(c == r))),
            ..bytemuck::Zeroable::zeroed()
        },
        rt: Some(std::sync::Arc::new(rt)),
        rt_uniform: rt_bvh::RtUniform {
            counts: [u32::from(enabled), 1, 1, 0],
            camera_pos: [0., 0., 2., 0.],
            sun_color: [1.; 4],
            sun_dir: [0., 0., 1., 1.],
            params: [0.75, 0., 0., 0.],
            ..Default::default()
        },
        rt_scale: 1.0,
        camera_pos: None,
    };
    ui.push_scene(scene);
}

fn check_pixels(ui: &mut renderer::Ui, samples: &[u32], expected: &[u8]) {
    use wgpu as w;
    let [width, height] = ui.gpu.drawable();
    let size = w::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let target = ui.gpu.device.create_texture(&w::TextureDescriptor {
        label: Some("frame readback"),
        size,
        format: ui.gpu.format(),
        dimension: w::TextureDimension::D2,
        mip_level_count: 1,
        sample_count: 1,
        usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    ui.draw_to(&target.create_view(&Default::default()))
        .unwrap();
    let gpu = &ui.gpu;
    let result = gpu.device.create_buffer(&w::BufferDescriptor {
        label: None,
        size: samples.len() as u64 * 4,
        usage: w::BufferUsages::COPY_DST | w::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    for (i, eighths) in samples.iter().enumerate() {
        let mut src = target.as_image_copy();
        src.origin = w::Origin3d {
            x: size.width * eighths / 8,
            y: size.height / 2,
            z: 0,
        };
        encoder.copy_texture_to_buffer(
            src,
            w::TexelCopyBufferInfo {
                buffer: &result,
                layout: w::TexelCopyBufferLayout {
                    offset: i as u64 * 4,
                    ..Default::default()
                },
            },
            w::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
    }
    gpu.queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    result
        .slice(..)
        .map_async(w::MapMode::Read, move |status| tx.send(status).unwrap());
    gpu.device.poll(w::Maintain::Wait);
    rx.recv().unwrap().unwrap();
    let mut actual = result.slice(..).get_mapped_range().to_vec();
    if matches!(
        gpu.format(),
        w::TextureFormat::Bgra8Unorm | w::TextureFormat::Bgra8UnormSrgb
    ) {
        for px in actual.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }
    assert_eq!(actual.as_slice(), expected);
}
