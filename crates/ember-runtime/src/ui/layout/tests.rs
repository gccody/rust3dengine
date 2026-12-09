//! Layout pass tests: anchors, pivots, stretch, layout groups, content fitting, scale modes,
//! DPI, scrolling, clipping, hit testing and world-space canvases.

use ember_core::assets::FsAssetSource;
use ember_core::glam::Vec4;
use ember_core::ui::{
    UiAlign, UiButton, UiContentFit, UiFit, UiGroup, UiImage, UiLayout, UiLayoutElement,
    UiLayoutKind, UiRect, UiScrollView, UiSlider, UiText, UiToggle,
};
use ember_core::{Transform, World};

use super::*;

fn assets() -> FsAssetSource {
    FsAssetSource::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../projects/sandbox"
    ))
}

fn camera() -> CameraDesc {
    CameraDesc::look_at(
        Vec3::new(0.0, 0.0, 10.0),
        Vec3::ZERO,
        60f32.to_radians(),
        0.1,
        100.0,
    )
}

fn run(world: &World, screen: Vec2, dpi: f32) -> ComputedLayout {
    let mut res = UiResources::default();
    compute_layout(
        world,
        &assets(),
        &mut res,
        &LayoutParams {
            screen,
            dpi,
            camera: &camera(),
        },
    )
}

/// A constant-pixel-size canvas (1 unit = 1 pixel at DPI 1).
fn pixel_canvas(world: &mut World) -> EntityId {
    let c = world.spawn_named("Canvas");
    world
        .insert(
            c,
            UiCanvas {
                scale_mode: UiScaleMode::ConstantPixelSize,
                ..UiCanvas::default()
            },
        )
        .unwrap();
    c
}

fn element(world: &mut World, parent: EntityId, rect: UiRect) -> EntityId {
    let e = world.spawn_named("el");
    world.set_parent(e, Some(parent)).unwrap();
    world.insert(e, rect).unwrap();
    e
}

fn rect_of(l: &ComputedLayout, e: EntityId) -> Rect2 {
    l.node(e).expect("laid out").rect
}

fn near(a: Vec2, b: Vec2) -> bool {
    (a - b).abs().max_element() < 0.01
}

fn assert_rect(r: Rect2, min: (f32, f32), size: (f32, f32)) {
    assert!(
        near(r.min, Vec2::new(min.0, min.1)) && near(r.size(), Vec2::new(size.0, size.1)),
        "got {r:?}, expected min {min:?} size {size:?}"
    );
}

#[test]
fn anchors_pivots_and_stretch() {
    let mut w = World::new();
    let c = pixel_canvas(&mut w);
    // Centred, fixed size.
    let centred = element(
        &mut w,
        c,
        UiRect::centered(Vec2::ZERO, Vec2::new(200.0, 100.0)),
    );
    // Top-right corner, pivot at its top-right, inset by 10.
    let corner = element(
        &mut w,
        c,
        UiRect {
            anchor_min: Vec2::new(1.0, 0.0),
            anchor_max: Vec2::new(1.0, 0.0),
            pivot: Vec2::new(1.0, 0.0),
            position: Vec2::new(-10.0, 10.0),
            size: Vec2::new(50.0, 20.0),
            ..UiRect::default()
        },
    );
    // Stretched with 20-unit margins.
    let stretch = element(
        &mut w,
        c,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ONE,
            size: Vec2::splat(-40.0),
            ..UiRect::default()
        },
    );
    // Bottom bar: stretched horizontally, fixed height, at the bottom edge.
    let bar = element(
        &mut w,
        c,
        UiRect {
            anchor_min: Vec2::new(0.0, 1.0),
            anchor_max: Vec2::new(1.0, 1.0),
            pivot: Vec2::new(0.5, 1.0),
            size: Vec2::new(0.0, 30.0),
            ..UiRect::default()
        },
    );
    let child = element(&mut w, stretch, UiRect::stretch());
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_rect(rect_of(&l, centred), (300.0, 250.0), (200.0, 100.0));
    assert_rect(rect_of(&l, corner), (740.0, 10.0), (50.0, 20.0));
    assert_rect(rect_of(&l, stretch), (20.0, 20.0), (760.0, 560.0));
    assert_rect(rect_of(&l, bar), (0.0, 570.0), (800.0, 30.0));
    assert_rect(rect_of(&l, child), (20.0, 20.0), (760.0, 560.0));
    assert_eq!(l.node(child).unwrap().depth, 2);
    assert_eq!(l.node(child).unwrap().parent, l.index_of(stretch));
    // Resizing the screen moves anchored elements, not their sizes.
    let l = run(&w, Vec2::new(1000.0, 500.0), 1.0);
    assert_rect(rect_of(&l, corner), (940.0, 10.0), (50.0, 20.0));
    assert_rect(rect_of(&l, stretch), (20.0, 20.0), (960.0, 460.0));
    // Negative sizes clamp to zero.
    w.insert(
        centred,
        UiRect {
            size: Vec2::new(-5.0, 10.0),
            ..UiRect::default()
        },
    )
    .unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_eq!(rect_of(&l, centred).size().x, 0.0);
}

#[test]
fn solve_inverts_anchored_rect_and_presets_keep_the_rect() {
    let parent = Rect2::from_min_size(Vec2::new(10.0, 20.0), Vec2::new(400.0, 300.0));
    let mut r = UiRect {
        anchor_min: Vec2::new(0.2, 0.1),
        anchor_max: Vec2::new(0.8, 0.1),
        pivot: Vec2::new(0.3, 0.7),
        position: Vec2::new(5.0, -3.0),
        size: Vec2::new(-20.0, 40.0),
        ..UiRect::default()
    };
    let current = anchored_rect(parent, &r, [None, None]);
    let target = current.translate(Vec2::new(7.0, 9.0));
    let (p, s) = solve_position_size(parent, &r, target);
    r.position = p;
    r.size = s;
    let back = anchored_rect(parent, &r, [None, None]);
    assert!(near(back.min, target.min) && near(back.max, target.max));
    for preset in AnchorPreset::ALL {
        assert_eq!(AnchorPreset::from_name(preset.name()), Some(preset));
        let moved = apply_anchor_preset(&r, preset, parent, back, false, false);
        let after = anchored_rect(parent, &moved, [None, None]);
        assert!(
            near(after.min, back.min) && near(after.max, back.max),
            "{preset:?} moved the rect"
        );
        let (amin, amax) = preset.anchors();
        assert_eq!((moved.anchor_min, moved.anchor_max), (amin, amax));
    }
    // Snapping stretches to zero margins and keeps fixed sizes.
    let snapped = apply_anchor_preset(&r, AnchorPreset::StretchAll, parent, back, true, true);
    assert_eq!(snapped.pivot, Vec2::splat(0.5));
    assert_eq!(anchored_rect(parent, &snapped, [None, None]), parent);
    let tl = apply_anchor_preset(&r, AnchorPreset::TopLeft, parent, back, true, true);
    let after = anchored_rect(parent, &tl, [None, None]);
    assert!(near(after.min, parent.min) && near(after.size(), back.size()));
    assert_eq!(AnchorPreset::from_name("nope"), None);
}

#[test]
fn scale_modes_at_several_resolutions_and_dpi() {
    let mut c = UiCanvas::default();
    // Scale with screen size: match 0.5 between width and height (log blend).
    for (screen, expected) in [
        (Vec2::new(1920.0, 1080.0), 1.0),
        (Vec2::new(3840.0, 2160.0), 2.0),
        (Vec2::new(960.0, 540.0), 0.5),
        (Vec2::new(1920.0, 540.0), 0.5f32.sqrt()),
    ] {
        let s = canvas_scale(&c, screen, 2.0);
        assert!((s - expected).abs() < 1e-4, "{screen}: {s}");
    }
    c.match_width_or_height = 0.0;
    assert!((canvas_scale(&c, Vec2::new(1920.0, 540.0), 1.0) - 1.0).abs() < 1e-5);
    c.match_width_or_height = 1.0;
    assert!((canvas_scale(&c, Vec2::new(1920.0, 540.0), 1.0) - 0.5).abs() < 1e-5);
    // Scales are logical pixels per unit. Constant pixel size: `scale_factor` physical
    // pixels whatever the display, so fewer logical pixels at DPI 2.
    c.scale_mode = UiScaleMode::ConstantPixelSize;
    c.scale_factor = 1.5;
    assert_eq!(canvas_scale(&c, Vec2::new(100.0, 100.0), 1.0), 1.5);
    assert_eq!(canvas_scale(&c, Vec2::new(100.0, 100.0), 2.0), 0.75);
    // Constant physical size: logical pixels already follow the DPI.
    c.scale_mode = UiScaleMode::ConstantPhysicalSize;
    c.scale_factor = 1.0;
    assert_eq!(canvas_scale(&c, Vec2::new(100.0, 100.0), 2.0), 1.0);
    assert_eq!(canvas_scale(&c, Vec2::new(100.0, 100.0), f32::NAN), 1.0);
    c.scale_factor = -3.0;
    assert_eq!(canvas_scale(&c, Vec2::new(100.0, 100.0), 1.0), 1.0);

    // The same UI covers the same fraction of the screen at every resolution.
    let mut w = World::new();
    let canvas = w.spawn_named("Canvas");
    w.insert(canvas, UiCanvas::default()).unwrap();
    let panel = element(
        &mut w,
        canvas,
        UiRect::centered(Vec2::ZERO, Vec2::new(960.0, 540.0)),
    );
    for screen in [Vec2::new(1280.0, 720.0), Vec2::new(2560.0, 1440.0)] {
        let l = run(&w, screen, 1.0);
        let r = l.screen_rect(l.index_of(panel).unwrap());
        assert!(near(r.size(), screen * 0.5), "{screen}: {r:?}");
        assert!(near(r.center(), screen * 0.5));
    }
    // Physical size: the same logical size at every DPI (the host turns it into twice the
    // physical pixels at DPI 2); constant pixel size halves in logical pixels at DPI 2.
    w.insert(
        canvas,
        UiCanvas {
            scale_mode: UiScaleMode::ConstantPhysicalSize,
            ..UiCanvas::default()
        },
    )
    .unwrap();
    let small = element(
        &mut w,
        canvas,
        UiRect::centered(Vec2::ZERO, Vec2::new(100.0, 50.0)),
    );
    let l1 = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let l2 = run(&w, Vec2::new(800.0, 600.0), 2.0);
    let r1 = l1.screen_rect(l1.index_of(small).unwrap());
    let r2 = l2.screen_rect(l2.index_of(small).unwrap());
    assert!(near(r1.size(), Vec2::new(100.0, 50.0)));
    assert!(near(r2.size(), Vec2::new(100.0, 50.0)));
    w.get_mut::<UiCanvas>(canvas).unwrap().scale_mode = UiScaleMode::ConstantPixelSize;
    let l3 = run(&w, Vec2::new(800.0, 600.0), 2.0);
    let r3 = l3.screen_rect(l3.index_of(small).unwrap());
    assert!(near(r3.size(), Vec2::new(50.0, 25.0)), "{r3:?}");
}

fn layout_with(kind: UiLayoutKind) -> UiLayout {
    UiLayout {
        kind,
        padding: Vec4::new(10.0, 5.0, 10.0, 5.0),
        spacing: Vec2::new(4.0, 6.0),
        child_align: UiAlign::TopLeft,
        control_width: true,
        control_height: true,
        expand_width: false,
        expand_height: false,
        ..UiLayout::default()
    }
}

fn sized(world: &mut World, parent: EntityId, pref: Vec2, flex: Vec2) -> EntityId {
    let e = element(world, parent, UiRect::default());
    world
        .insert(
            e,
            UiLayoutElement {
                min_size: Vec2::splat(-1.0),
                preferred_size: pref,
                flexible: flex,
                ignore_layout: false,
            },
        )
        .unwrap();
    e
}

#[test]
fn horizontal_and_vertical_layouts() {
    let mut w = World::new();
    let c = pixel_canvas(&mut w);
    let row = element(
        &mut w,
        c,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ZERO,
            pivot: Vec2::ZERO,
            size: Vec2::new(300.0, 50.0),
            ..UiRect::default()
        },
    );
    w.insert(row, layout_with(UiLayoutKind::Horizontal))
        .unwrap();
    let a = sized(&mut w, row, Vec2::new(50.0, 20.0), Vec2::ZERO);
    let b = sized(&mut w, row, Vec2::new(30.0, 20.0), Vec2::new(1.0, 0.0));
    let cc = sized(&mut w, row, Vec2::new(30.0, 20.0), Vec2::new(3.0, 0.0));
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    // Inner width 280, gaps 8, preferred 110: 162 spare split 1:3 between b and c.
    assert_rect(rect_of(&l, a), (10.0, 5.0), (50.0, 20.0));
    assert_rect(rect_of(&l, b), (64.0, 5.0), (70.5, 20.0));
    assert_rect(rect_of(&l, cc), (138.5, 5.0), (151.5, 20.0));
    assert!(l.node(a).unwrap().controlled);
    // Expanding heights fill the inner height.
    let mut lay = layout_with(UiLayoutKind::Horizontal);
    lay.expand_height = true;
    w.insert(row, lay.clone()).unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_rect(rect_of(&l, a), (10.0, 5.0), (50.0, 40.0));
    // Too little room: sizes shrink from preferred towards minimum.
    w.insert(
        row,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ZERO,
            pivot: Vec2::ZERO,
            size: Vec2::new(83.0, 50.0),
            ..UiRect::default()
        },
    )
    .unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    // Inner 63 - gaps 8 = 55 of 110 preferred (min 0): half of each.
    assert!(near(rect_of(&l, a).size(), Vec2::new(25.0, 40.0)));
    assert!(near(rect_of(&l, b).size(), Vec2::new(15.0, 40.0)));
    // Reverse order and centre alignment without control.
    lay.reverse = true;
    lay.control_width = false;
    lay.control_height = false;
    lay.child_align = UiAlign::Center;
    w.insert(row, lay).unwrap();
    w.insert(
        row,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ZERO,
            pivot: Vec2::ZERO,
            size: Vec2::new(300.0, 50.0),
            ..UiRect::default()
        },
    )
    .unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    // Children keep their own 100×100 rect size; total 308 overflows the inner width, so
    // the block starts at the left padding, last child first.
    assert_rect(rect_of(&l, cc), (10.0, -25.0), (100.0, 100.0));
    assert_rect(rect_of(&l, a), (218.0, -25.0), (100.0, 100.0));

    // A vertical layout of wrapped text gets heights for the assigned width.
    let mut w = World::new();
    let c = pixel_canvas(&mut w);
    let col = element(
        &mut w,
        c,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ZERO,
            pivot: Vec2::ZERO,
            size: Vec2::new(120.0, 400.0),
            ..UiRect::default()
        },
    );
    let mut v = layout_with(UiLayoutKind::Vertical);
    v.expand_width = true;
    w.insert(col, v).unwrap();
    let short = element(&mut w, col, UiRect::default());
    w.insert(
        short,
        UiText {
            text: "Hi".into(),
            size: 20.0,
            ..UiText::default()
        },
    )
    .unwrap();
    let long = element(&mut w, col, UiRect::default());
    w.insert(
        long,
        UiText {
            text: "A much longer line of text that has to wrap".into(),
            size: 20.0,
            ..UiText::default()
        },
    )
    .unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let (rs, rl) = (rect_of(&l, short), rect_of(&l, long));
    assert!(
        near(Vec2::new(rs.size().x, rl.size().x), Vec2::splat(100.0)),
        "expanded to the inner width"
    );
    assert!(rl.size().y > rs.size().y * 2.5, "wrapped: {rs:?} {rl:?}");
    assert!((rl.min.y - (rs.max.y + 6.0)).abs() < 0.01, "spacing");
}

#[test]
fn nested_layouts_and_content_fit() {
    let mut w = World::new();
    let c = pixel_canvas(&mut w);
    // A vertical list sized to its content, holding two rows of fixed-size items.
    let list = element(
        &mut w,
        c,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ZERO,
            pivot: Vec2::ZERO,
            size: Vec2::new(10.0, 10.0),
            ..UiRect::default()
        },
    );
    w.insert(list, layout_with(UiLayoutKind::Vertical)).unwrap();
    w.insert(
        list,
        UiContentFit {
            horizontal: UiFit::Preferred,
            vertical: UiFit::Preferred,
        },
    )
    .unwrap();
    let mut rows = Vec::new();
    for n in [2, 3] {
        let row = element(&mut w, list, UiRect::default());
        w.insert(row, layout_with(UiLayoutKind::Horizontal))
            .unwrap();
        for _ in 0..n {
            sized(&mut w, row, Vec2::new(40.0, 30.0), Vec2::ZERO);
        }
        rows.push(row);
    }
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    // Row preferred: padding 20 + n*40 + gaps; height 10 + 30 = 40.
    let r0 = rect_of(&l, rows[0]);
    let r1 = rect_of(&l, rows[1]);
    assert!(
        near(r0.size(), Vec2::new(20.0 + 80.0 + 4.0, 40.0)),
        "{r0:?}"
    );
    assert!(
        near(r1.size(), Vec2::new(20.0 + 120.0 + 8.0, 40.0)),
        "{r1:?}"
    );
    // The list fits the widest row plus padding, and both rows plus spacing.
    let lr = rect_of(&l, list);
    assert!(
        near(lr.size(), Vec2::new(148.0 + 20.0, 40.0 + 6.0 + 40.0 + 10.0)),
        "{lr:?}"
    );
    // Grandchildren are placed inside their rows.
    let first = w.children(rows[1])[0];
    assert_rect(
        rect_of(&l, first),
        (r1.min.x + 10.0, r1.min.y + 5.0),
        (40.0, 30.0),
    );
    // Elements that ignore the layout use their anchors.
    let free = sized(&mut w, list, Vec2::new(5.0, 5.0), Vec2::ZERO);
    w.insert(
        free,
        UiLayoutElement {
            ignore_layout: true,
            ..UiLayoutElement::default()
        },
    )
    .unwrap();
    w.insert(free, UiRect::stretch()).unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_eq!(rect_of(&l, free), rect_of(&l, list));
    assert!(!l.node(free).unwrap().controlled);
    // Text fits its content: preferred width of the unwrapped string.
    let label = element(&mut w, c, UiRect::default());
    w.insert(
        label,
        UiText {
            text: "fit me".into(),
            size: 30.0,
            wrap: false,
            ..UiText::default()
        },
    )
    .unwrap();
    w.insert(
        label,
        UiContentFit {
            horizontal: UiFit::Preferred,
            vertical: UiFit::Preferred,
        },
    )
    .unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let r = rect_of(&l, label);
    assert!(r.size().x > 50.0 && r.size().x < 120.0, "{r:?}");
    assert!(r.size().y > 25.0 && r.size().y < 50.0, "{r:?}");
    assert!(
        near(r.center(), Vec2::new(400.0, 300.0)),
        "pivot stays centred"
    );
    // Text measured at DPI 2 has the same size in canvas units.
    w.insert(
        c,
        UiCanvas {
            scale_mode: UiScaleMode::ConstantPhysicalSize,
            ..UiCanvas::default()
        },
    )
    .unwrap();
    let l2 = run(&w, Vec2::new(1600.0, 1200.0), 2.0);
    let r2 = rect_of(&l2, label);
    assert!(
        (r2.size() - r.size()).abs().max_element() < 1.0,
        "{r:?} vs {r2:?}"
    );
}

#[test]
fn grid_layout() {
    let mut w = World::new();
    let c = pixel_canvas(&mut w);
    let grid = element(
        &mut w,
        c,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ZERO,
            pivot: Vec2::ZERO,
            size: Vec2::new(250.0, 400.0),
            ..UiRect::default()
        },
    );
    let mut g = layout_with(UiLayoutKind::Grid);
    g.padding = Vec4::ZERO;
    g.spacing = Vec2::splat(10.0);
    g.cell_size = Vec2::new(70.0, 50.0);
    w.insert(grid, g.clone()).unwrap();
    let cells: Vec<EntityId> = (0..5)
        .map(|_| element(&mut w, grid, UiRect::default()))
        .collect();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    // 250 wide fits 3 columns of 70 + 10.
    assert_rect(rect_of(&l, cells[0]), (0.0, 0.0), (70.0, 50.0));
    assert_rect(rect_of(&l, cells[2]), (160.0, 0.0), (70.0, 50.0));
    assert_rect(rect_of(&l, cells[3]), (0.0, 60.0), (70.0, 50.0));
    g.columns = 2;
    g.child_align = UiAlign::Top;
    w.insert(grid, g).unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    // Two columns (150 wide) centred in 250.
    assert_rect(rect_of(&l, cells[1]), (130.0, 0.0), (70.0, 50.0));
    assert_rect(rect_of(&l, cells[4]), (50.0, 120.0), (70.0, 50.0));
}

#[test]
fn scroll_views_clip_and_clamp() {
    let mut w = World::new();
    let c = pixel_canvas(&mut w);
    let view = element(
        &mut w,
        c,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ZERO,
            pivot: Vec2::ZERO,
            position: Vec2::new(100.0, 100.0),
            size: Vec2::new(200.0, 100.0),
            ..UiRect::default()
        },
    );
    let content = element(
        &mut w,
        view,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::new(1.0, 0.0),
            pivot: Vec2::ZERO,
            size: Vec2::new(0.0, 300.0),
            ..UiRect::default()
        },
    );
    let item = element(
        &mut w,
        content,
        UiRect {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ZERO,
            pivot: Vec2::ZERO,
            position: Vec2::new(0.0, 150.0),
            size: Vec2::new(50.0, 20.0),
            ..UiRect::default()
        },
    );
    w.insert(item, UiImage::default()).unwrap();
    w.insert(
        view,
        UiScrollView {
            content,
            offset: Vec2::new(0.0, 120.0),
            ..UiScrollView::default()
        },
    )
    .unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let info = l.scroll[&view];
    assert_eq!(info.max, Vec2::new(0.0, 200.0));
    assert_eq!(info.offset, Vec2::new(0.0, 120.0));
    assert_rect(rect_of(&l, content), (100.0, -20.0), (200.0, 300.0));
    assert_rect(rect_of(&l, item), (100.0, 130.0), (50.0, 20.0));
    let clip = l.node(item).unwrap().clip.unwrap();
    assert_eq!(
        clip,
        Rect2::from_min_size(Vec2::new(100.0, 100.0), Vec2::new(200.0, 100.0))
    );
    // Hit testing respects the clip: the part of the content outside the viewport is not hit.
    let any = |_: &UiNode| true;
    assert_eq!(
        l.hit_test(Vec2::new(110.0, 140.0), any)
            .map(|i| l.nodes[i].entity),
        Some(item)
    );
    assert_eq!(
        l.hit_test(Vec2::new(110.0, 90.0), any)
            .map(|i| l.nodes[i].entity),
        None,
        "content above the viewport is clipped"
    );
    // Offsets beyond the content are clamped; horizontal offsets are ignored.
    w.get_mut::<UiScrollView>(view).unwrap().offset = Vec2::new(50.0, 999.0);
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_eq!(l.scroll[&view].offset, Vec2::new(0.0, 200.0));
    assert_rect(rect_of(&l, content), (100.0, -100.0), (200.0, 300.0));
}

#[test]
fn hit_testing_with_overlap_rotation_and_groups() {
    let mut w = World::new();
    let c = pixel_canvas(&mut w);
    let back = element(
        &mut w,
        c,
        UiRect::centered(Vec2::ZERO, Vec2::new(200.0, 200.0)),
    );
    let front = element(
        &mut w,
        c,
        UiRect::centered(Vec2::new(50.0, 0.0), Vec2::new(100.0, 100.0)),
    );
    let any = |_: &UiNode| true;
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let hit = |l: &ComputedLayout, p: Vec2| l.hit_test(p, any).map(|i| l.nodes[i].entity);
    assert_eq!(
        hit(&l, Vec2::new(450.0, 300.0)),
        Some(front),
        "later sibling is on top"
    );
    assert_eq!(hit(&l, Vec2::new(320.0, 300.0)), Some(back));
    assert_eq!(hit(&l, Vec2::new(10.0, 10.0)), None);
    // z order overrides hierarchy order.
    w.get_mut::<UiRect>(back).unwrap().z_order = 1;
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_eq!(hit(&l, Vec2::new(450.0, 300.0)), Some(back));
    // Rotation is applied about the pivot for hits and drawing.
    w.get_mut::<UiRect>(back).unwrap().z_order = 0;
    w.insert(
        front,
        UiRect {
            position: Vec2::ZERO,
            size: Vec2::new(200.0, 20.0),
            rotation: 90.0,
            ..UiRect::default()
        },
    )
    .unwrap();
    w.get_mut::<UiRect>(back).unwrap().visible = false;
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_eq!(
        hit(&l, Vec2::new(400.0, 380.0)),
        Some(front),
        "vertical after rotating"
    );
    assert_eq!(hit(&l, Vec2::new(480.0, 300.0)), None);
    let corners = l.screen_corners(l.index_of(front).unwrap()).unwrap();
    assert!(near(corners[0], Vec2::new(410.0, 200.0)), "{corners:?}");
    assert!(l.node(back).is_none(), "hidden elements are not laid out");
    // Groups pass their flags down.
    w.get_mut::<UiRect>(back).unwrap().visible = true;
    w.insert(
        back,
        UiGroup {
            alpha: 0.5,
            interactable: false,
            blocks_raycasts: false,
            ignore_parent_groups: false,
        },
    )
    .unwrap();
    let inner = element(&mut w, back, UiRect::stretch());
    w.insert(
        inner,
        UiGroup {
            alpha: 0.5,
            ..UiGroup::default()
        },
    )
    .unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let n = l.node(inner).unwrap();
    assert_eq!(
        (n.alpha, n.interactable, n.blocks_raycasts),
        (0.25, false, false)
    );
    w.get_mut::<UiGroup>(inner).unwrap().ignore_parent_groups = true;
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let n = l.node(inner).unwrap();
    assert_eq!(
        (n.alpha, n.interactable, n.blocks_raycasts),
        (0.5, true, true)
    );
}

#[test]
fn widget_drives() {
    let mut w = World::new();
    let c = pixel_canvas(&mut w);
    let slider = element(
        &mut w,
        c,
        UiRect::centered(Vec2::ZERO, Vec2::new(200.0, 20.0)),
    );
    let fill = element(&mut w, slider, UiRect::stretch());
    let handle = element(
        &mut w,
        slider,
        UiRect::centered(Vec2::ZERO, Vec2::new(10.0, 0.0)),
    );
    w.insert(
        slider,
        UiSlider {
            value: 25.0,
            max: 100.0,
            fill,
            handle,
            ..UiSlider::default()
        },
    )
    .unwrap();
    let toggle = element(&mut w, c, UiRect::default());
    let check = element(&mut w, toggle, UiRect::stretch());
    w.insert(
        toggle,
        UiToggle {
            graphic: check,
            ..UiToggle::default()
        },
    )
    .unwrap();
    w.insert(toggle, UiButton::default()).unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_rect(rect_of(&l, fill), (300.0, 290.0), (50.0, 20.0));
    assert_rect(rect_of(&l, handle), (345.0, 290.0), (10.0, 20.0));
    assert!(l.node(check).is_none(), "unchecked graphic hidden");
    w.get_mut::<UiToggle>(toggle).unwrap().is_on = true;
    w.get_mut::<UiSlider>(slider).unwrap().direction = UiSliderDirection::RightToLeft;
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert!(l.node(check).is_some());
    assert_rect(rect_of(&l, fill), (450.0, 290.0), (50.0, 20.0));
    assert_eq!(
        slider_t(&UiSlider {
            value: f32::NAN,
            ..UiSlider::default()
        }),
        0.0
    );
    assert_eq!(
        slider_t(&UiSlider {
            min: 1.0,
            max: 1.0,
            ..UiSlider::default()
        }),
        0.0
    );
}

#[test]
fn world_space_canvases_project_and_unproject() {
    let mut w = World::new();
    let canvas = w.spawn_named("World Canvas");
    w.insert(
        canvas,
        UiCanvas {
            render_mode: UiRenderMode::WorldSpace,
            reference_resolution: Vec2::new(200.0, 100.0),
            world_scale: 0.01,
            ..UiCanvas::default()
        },
    )
    .unwrap();
    w.insert(
        canvas,
        Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)),
    )
    .unwrap();
    let bar = element(&mut w, canvas, UiRect::stretch());
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let i = l.index_of(bar).unwrap();
    let r = l.screen_rect(i);
    // A 2 m × 1 m panel 10 m in front of a 60° camera, centred 1 m above the view centre.
    let px_per_m = 300.0 / (30f32.to_radians().tan() * 10.0);
    assert!((r.size().x - 2.0 * px_per_m).abs() < 1.0, "{r:?}");
    assert!((r.center().x - 400.0).abs() < 0.5);
    assert!((r.center().y - (300.0 - px_per_m)).abs() < 0.5, "{r:?}");
    assert!((l.canvases[0].scale - 0.01 * px_per_m).abs() < 0.01);
    // A screen point maps back onto the canvas.
    let p = l.to_screen(i, Vec2::new(50.0, 25.0)).unwrap();
    let back = l.from_screen(i, p).unwrap();
    assert!(near(back, Vec2::new(50.0, 25.0)), "{back}");
    assert_eq!(
        l.hit_test(p, |_| true).map(|j| l.nodes[j].entity),
        Some(bar)
    );
    // Behind the camera: not drawn at all.
    w.insert(
        canvas,
        Transform::from_translation(Vec3::new(0.0, 0.0, 20.0)),
    )
    .unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert!(l.canvases.is_empty() && l.nodes.is_empty());
}

#[test]
fn world_space_canvases_carry_their_depth_plane() {
    let mut w = World::new();
    let canvas = w.spawn_named("Tilted Canvas");
    w.insert(
        canvas,
        UiCanvas {
            render_mode: UiRenderMode::WorldSpace,
            reference_resolution: Vec2::new(200.0, 100.0),
            world_scale: 0.01,
            ..UiCanvas::default()
        },
    )
    .unwrap();
    let mut t = Transform::from_translation(Vec3::new(0.5, 0.2, -1.0));
    t.rotation = Quat::from_rotation_y(0.7) * Quat::from_rotation_x(-0.3);
    w.insert(canvas, t).unwrap();
    element(&mut w, canvas, UiRect::stretch());
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let info = &l.canvases[0];
    let CanvasMap::World(map) = info.map else {
        panic!("world canvas expected");
    };
    let plane = info.depth.expect("depth-tested by default");
    // Anywhere on the canvas, the plane gives the projected point's own depth.
    for p in [
        Vec2::new(10.0, 10.0),
        Vec2::new(190.0, 20.0),
        Vec2::new(100.0, 90.0),
    ] {
        let world = map.plane_to_world.transform_point3(p.extend(0.0));
        let clip = map.view_proj * world.extend(1.0);
        let ndc_z = clip.z / clip.w;
        let screen = map.project(p).unwrap();
        let got = plane.depth_at(screen);
        assert!(
            (got - ndc_z).abs() <= ndc_z.abs() * 1e-4 + 1e-7,
            "{p}: {got} vs {ndc_z}"
        );
    }
    // Off: no plane; screen canvases never have one.
    w.get_mut::<UiCanvas>(canvas).unwrap().depth_test = false;
    assert!(
        run(&w, Vec2::new(800.0, 600.0), 1.0).canvases[0]
            .depth
            .is_none()
    );
    let screen = pixel_canvas(&mut w);
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let i = l.canvases.iter().position(|c| c.entity == screen).unwrap();
    assert!(l.canvases[i].depth.is_none());
}

#[test]
fn ordering_and_robustness() {
    let mut w = World::new();
    // No canvas: nothing to do.
    assert!(run(&w, Vec2::new(800.0, 600.0), 1.0).nodes.is_empty());
    let top = pixel_canvas(&mut w);
    let bottom = pixel_canvas(&mut w);
    w.get_mut::<UiCanvas>(bottom).unwrap().sort_order = -1;
    let a = element(&mut w, top, UiRect::default());
    let b = element(&mut w, bottom, UiRect::default());
    // Organizational entities without a rect pass the parent rect through.
    let group = w.spawn_named("group");
    w.set_parent(group, Some(top)).unwrap();
    let nested = element(&mut w, group, UiRect::stretch());
    // A nested canvas is a plain element.
    let inner_canvas = element(&mut w, top, UiRect::stretch());
    w.insert(inner_canvas, UiCanvas::default()).unwrap();
    // Non-finite values do not poison the layout.
    w.insert(
        a,
        UiRect {
            position: Vec2::new(f32::NAN, 0.0),
            rotation: f32::INFINITY,
            ..UiRect::default()
        },
    )
    .unwrap();
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_eq!(l.canvases.len(), 2);
    assert_eq!(l.canvases[0].entity, bottom, "lower sort order first");
    assert!(l.index_of(b).unwrap() < l.index_of(a).unwrap());
    assert_eq!(rect_of(&l, nested).size(), Vec2::new(800.0, 600.0));
    assert!(l.node(inner_canvas).is_some());
    assert!(rect_of(&l, a).min.is_finite());
    let n = l.node(a).unwrap();
    assert!(n.xform.is_finite());
    // Deterministic: the same world gives the same layout.
    let l2 = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_eq!(l.nodes, l2.nodes);
}

#[test]
fn inactive_entities_are_not_laid_out() {
    let mut w = World::new();
    let canvas = pixel_canvas(&mut w);
    let full = UiRect {
        anchor_min: Vec2::ZERO,
        anchor_max: Vec2::ONE,
        size: Vec2::ZERO,
        ..UiRect::default()
    };
    let panel = element(&mut w, canvas, full.clone());
    let child = element(&mut w, panel, full.clone());
    let other = element(&mut w, canvas, full);
    let screen = Vec2::new(400.0, 300.0);
    let p = Vec2::new(200.0, 150.0);
    let l = run(&w, screen, 1.0);
    assert!(l.node(panel).is_some() && l.node(child).is_some());
    // A deactivated element takes its subtree with it, and is not hit.
    w.set_active(panel, false).unwrap();
    let l = run(&w, screen, 1.0);
    assert!(l.node(panel).is_none() && l.node(child).is_none());
    assert!(l.node(other).is_some(), "siblings stay");
    let hit = l.hit_test(p, |_| true).map(|i| l.nodes[i].entity);
    assert_eq!(hit, Some(other));
    // A deactivated canvas draws nothing at all.
    w.set_active(panel, true).unwrap();
    w.set_active(canvas, false).unwrap();
    let l = run(&w, screen, 1.0);
    assert!(l.nodes.is_empty() && l.canvases.is_empty());
    assert!(l.hit_test(p, |_| true).is_none());
    // So does a canvas under an inactive parent.
    w.set_active(canvas, true).unwrap();
    let root = w.spawn_named("root");
    w.set_parent(canvas, Some(root)).unwrap();
    w.set_active(root, false).unwrap();
    assert!(run(&w, screen, 1.0).nodes.is_empty());
    w.set_active(root, true).unwrap();
    assert_eq!(run(&w, screen, 1.0).nodes.len(), 3);
}

#[test]
fn rotated_clipping_parents_clip_exactly() {
    let mut w = World::new();
    let c = pixel_canvas(&mut w);
    // A 200×200 panel centred on the screen, rotated by 45°: its bounding box is 283 wide.
    let panel = element(
        &mut w,
        c,
        UiRect {
            size: Vec2::new(200.0, 200.0),
            rotation: 45.0,
            clip_children: true,
            ..UiRect::default()
        },
    );
    // A child much larger than the panel.
    let child = element(
        &mut w,
        panel,
        UiRect::centered(Vec2::ZERO, Vec2::new(600.0, 600.0)),
    );
    let any = |_: &UiNode| true;
    let hit = |l: &ComputedLayout, p: Vec2| l.hit_test(p, any).map(|i| l.nodes[i].entity);
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let node = l.node(child).unwrap();
    let shape = node
        .clip_shape
        .as_ref()
        .expect("rotated clipper: exact shape");
    let bbox = node.clip.unwrap();
    assert!(
        (bbox.size().x - 200.0 * 2f32.sqrt()).abs() < 0.1,
        "{bbox:?}"
    );
    assert_eq!(shape.points().len(), 4);
    // Inside the bounding box but outside the diamond (its top-left corner): not hit.
    let corner = bbox.min + Vec2::splat(20.0);
    assert!(bbox.contains(corner) && !shape.contains(corner));
    assert_eq!(hit(&l, corner), None);
    assert_eq!(hit(&l, Vec2::new(400.0, 300.0)), Some(child));
    // Unrotated clippers keep using the (exact) scissor rect alone, also under a rotated
    // grandparent that does not clip.
    w.get_mut::<UiRect>(panel).unwrap().rotation = 0.0;
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert!(l.node(child).unwrap().clip_shape.is_none());
    // Nested clippers intersect: a rotated clipper inside an axis-aligned one.
    let inner = element(
        &mut w,
        child,
        UiRect {
            size: Vec2::new(100.0, 100.0),
            rotation: 30.0,
            clip_children: true,
            ..UiRect::default()
        },
    );
    let leaf = element(&mut w, inner, UiRect::stretch());
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let s = l.node(leaf).unwrap().clip_shape.clone().unwrap();
    assert!(s.contains(Vec2::new(400.0, 300.0)));
    assert!(
        !s.contains(Vec2::new(352.0, 252.0)),
        "outside the rotated square"
    );
}

#[test]
fn world_canvases_partly_behind_the_camera_are_cut_at_the_near_plane() {
    let mut w = World::new();
    let canvas = w.spawn_named("Floor Canvas");
    // A 20 m × 20 m canvas lying flat under the camera (which sits at z = 10 looking down
    // -Z): it stretches from z = 0 to z = 20, so its far half is behind the camera.
    w.insert(
        canvas,
        UiCanvas {
            render_mode: UiRenderMode::WorldSpace,
            reference_resolution: Vec2::new(2000.0, 2000.0),
            world_scale: 0.01,
            depth_test: false,
            ..UiCanvas::default()
        },
    )
    .unwrap();
    let mut t = Transform::from_translation(Vec3::new(0.0, -1.0, 10.0));
    t.rotation = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    w.insert(canvas, t).unwrap();
    let floor = element(&mut w, canvas, UiRect::stretch());
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    assert_eq!(l.canvases.len(), 1, "kept, not culled");
    let i = l.index_of(floor).unwrap();
    let poly = l.screen_polygon(i);
    assert!(
        poly.len() >= 3 && poly.iter().all(|p| p.is_finite()),
        "{poly:?}"
    );
    let r = l.screen_rect(i);
    assert!(
        r.size().x > 0.0 && r.max.y > 300.0,
        "below the horizon: {r:?}"
    );
    // The visible half-plane separates the canvas points in front of the near plane.
    let CanvasMap::World(map) = l.canvases[0].map else {
        panic!("world canvas expected");
    };
    let h = l.visible_half_plane(i).expect("cut");
    for p in [Vec2::new(1000.0, 100.0), Vec2::new(1000.0, 1900.0)] {
        assert_eq!(h.distance(p) >= 0.0, map.w_at(p) >= map.near_w, "{p}");
    }
    // A point of the floor in view is hit; the screen point "behind" (above the horizon)
    // never hits the part behind the camera.
    let any = |_: &UiNode| true;
    let below = Vec2::new(400.0, 500.0);
    assert_eq!(
        l.hit_test(below, any).map(|j| l.nodes[j].entity),
        Some(floor)
    );
    assert_eq!(l.hit_test(Vec2::new(400.0, 100.0), any), None);
    // A clipping element straddling the near plane clips its children to its visible part.
    w.get_mut::<UiRect>(floor).unwrap().clip_children = true;
    let leaf = element(&mut w, floor, UiRect::stretch());
    let l = run(&w, Vec2::new(800.0, 600.0), 1.0);
    let clip = l.node(leaf).unwrap().clip.unwrap();
    assert!(clip.size().x > 0.0 && clip.min.is_finite() && clip.max.is_finite());
}
