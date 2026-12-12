//! Mesh edit mode of the scene view: pick vertices, edges or faces of an
//! editable mesh (ProBuilder style) and move, rotate or scale them with the
//! usual gizmo and snapping, Shift+drag to extrude, and run the mesh
//! operations (extrude, inset, bevel, loop cut, subdivide, merge, weld,
//! delete, flip) from the floating toolbar, the context menu, the command
//! palette or the inspector.
//!
//! Testers blocking out levels had to leave the editor to change a wall's
//! shape: a box could only be scaled. Edit mode works on the
//! [`EditableMesh`] the object carries (blockout pieces and built-in shapes
//! are converted first, keeping their look), every operation is one undo
//! step through [`EditorCore`], and the picking, selection conversion and
//! drag maths are plain functions tested below. Keys while editing:
//! 1 / 2 / 3 vertex, edge and face mode, Delete removes faces, Ctrl+A
//! selects everything, Esc leaves.

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Stroke};
use ember_runtime::core::glam::{Affine3A, Quat, Vec2, Vec3};
use ember_runtime::core::{EditableMesh, EntityId, Transform};
use ember_runtime::renderer::CameraDesc;

use super::commands::Command;
use super::draw_tool::DrawShape;
use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use crate::camera::{screen_ray, world_to_screen};
use crate::core::EditorCore;
use crate::core::mesh_edit::{BooleanOp, ElementMode, MeshOp, MeshSelection};
use crate::gizmo::{Axis, Gizmo, GizmoDrag, GizmoMode, GizmoSpace, Snap};
use crate::snapping::ray_triangle;

/// Screen distance (pixels) within which a vertex or an edge is picked.
pub const PICK_PIXELS: f32 = 10.0;

/// One element of a mesh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Element {
    /// A vertex.
    Vertex(u32),
    /// An edge (`[low, high]`).
    Edge([u32; 2]),
    /// A face.
    Face(u32),
}

/// Mesh edit state of the editor (amounts outlive a session).
#[derive(Clone, Debug)]
pub struct MeshEditUi {
    /// The mesh being edited, if any.
    pub session: Option<Session>,
    /// Extrude distance of the toolbar (m).
    pub extrude: f32,
    /// Inset amount of the toolbar (m).
    pub inset: f32,
    /// Bevel width of the toolbar (m).
    pub bevel: f32,
}

impl Default for MeshEditUi {
    fn default() -> Self {
        Self {
            session: None,
            extrude: 0.5,
            inset: 0.2,
            bevel: 0.1,
        }
    }
}

/// Editing one object's mesh.
#[derive(Clone, Debug)]
pub struct Session {
    /// The object.
    pub id: EntityId,
    /// Which elements clicks pick.
    pub mode: ElementMode,
    /// The selected elements.
    pub selection: MeshSelection,
    /// The element under the cursor.
    pub hover: Option<Element>,
    /// The gizmo handle under the cursor.
    pub hover_axis: Option<Axis>,
    /// The handle under the cursor when the button went down.
    press_axis: Option<Axis>,
    /// A gizmo drag in progress.
    drag: Option<ElementDrag>,
    /// A box selection in progress (start, end, additive).
    marquee: Option<(Pos2, Pos2, bool)>,
}

impl Session {
    fn new(id: EntityId) -> Self {
        Self {
            id,
            mode: ElementMode::Face,
            selection: MeshSelection::default(),
            hover: None,
            hover_axis: None,
            press_axis: None,
            drag: None,
            marquee: None,
        }
    }

    /// Is a gizmo drag of elements in progress?
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// The axis being dragged.
    pub fn drag_axis(&self) -> Option<Axis> {
        self.drag.as_ref().map(|d| d.gizmo.axis)
    }
}

#[derive(Clone, Debug)]
struct ElementDrag {
    gizmo: GizmoDrag,
    /// The mesh when the drag began (after the extrusion of a Shift+drag).
    start: EditableMesh,
    /// The vertices that move.
    vertices: Vec<u32>,
    /// The object's world matrix.
    world: Affine3A,
}

/// The object whose mesh is being edited.
pub fn editing(ui: &UiState) -> Option<EntityId> {
    ui.mesh.session.as_ref().map(|s| s.id)
}

/// Enters mesh edit mode on `id`, converting a blockout piece or built-in
/// shape to an editable mesh first (one undo step).
pub fn enter(core: &mut EditorCore, ui: &mut UiState, id: EntityId) {
    if core.is_playing() {
        ui.error("Stop the game to edit meshes");
        return;
    }
    if let Err(e) = core.can_edit_mesh(id) {
        ui.error(e.to_string());
        return;
    }
    let converted = core.editable_mesh(id).is_none();
    if converted
        && ui
            .report(core.convert_to_editable_mesh(id), |_| String::new())
            .is_none()
    {
        return;
    }
    let Some(mesh) = core.editable_mesh(id) else {
        return;
    };
    core.selection.set(Some(id));
    ui.view_tools.placing = None;
    ui.view_tools.ruler_on = false;
    if ui.gizmo_mode == GizmoMode::Resize {
        ui.gizmo_mode = GizmoMode::Translate;
    }
    ui.mesh.session = Some(Session::new(id));
    let name = core.active_world().name(id);
    ui.status(format!(
        "{}Editing {name} ({} faces): click faces, 1 / 2 / 3 for vertices, edges, faces · Shift+drag a handle extrudes · Esc when done",
        if converted {
            "Converted to an editable mesh. "
        } else {
            ""
        },
        mesh.faces.len()
    ));
}

/// Leaves mesh edit mode (closing a drag in progress).
pub fn exit(core: &mut EditorCore, ui: &mut UiState) {
    if let Some(s) = ui.mesh.session.take()
        && s.drag.is_some()
        && core.is_editing()
    {
        core.end_edit();
    }
}

/// Ends the session when its object went away, stopped being an editable
/// mesh or is no longer the only selection, or the game started; drops
/// selected elements an undo removed.
pub fn settle(core: &mut EditorCore, ui: &mut UiState) {
    let Some(s) = &ui.mesh.session else {
        return;
    };
    let id = s.id;
    let mesh = core.editable_mesh(id);
    let keep = !core.is_playing()
        && mesh.is_some()
        && core.selection.len() == 1
        && core.selection.primary() == Some(id);
    if !keep {
        exit(core, ui);
        return;
    }
    if let (Some(mesh), Some(s)) = (mesh, ui.mesh.session.as_mut())
        && s.drag.is_none()
    {
        s.selection = s.selection.valid_in(&mesh);
        if s.hover.is_some_and(|e| !element_exists(&mesh, e)) {
            s.hover = None;
        }
    }
}

fn element_exists(mesh: &EditableMesh, e: Element) -> bool {
    match e {
        Element::Vertex(v) => (v as usize) < mesh.vertices.len(),
        Element::Face(f) => (f as usize) < mesh.faces.len(),
        Element::Edge(e) => mesh.edges().binary_search(&e).is_ok(),
    }
}

// ------------------------------------------------------------------ geometry

/// Where the camera sees a mesh.
#[derive(Clone, Copy, Debug)]
pub struct MeshView<'a> {
    /// The camera.
    pub cam: &'a CameraDesc,
    /// The view size in pixels.
    pub size: Vec2,
    /// The object's world matrix.
    pub world: Affine3A,
}

impl MeshView<'_> {
    /// Screen position (view pixels) of a mesh-space point.
    pub fn project(&self, p: Vec3) -> Option<Vec2> {
        world_to_screen(self.cam, self.world.transform_point3(p), self.size)
    }

    /// The camera ray through view pixel `at`, in world space.
    pub fn ray(&self, at: Vec2) -> (Vec3, Vec3) {
        screen_ray(self.cam, at, self.size)
    }

    /// Does face `f` face the camera?
    pub fn front_facing(&self, mesh: &EditableMesh, f: usize) -> bool {
        let n = self.world.transform_vector3(mesh.face_normal(f));
        let c = self.world.transform_point3(mesh.face_center(f));
        let Some(s) = world_to_screen(self.cam, c, self.size) else {
            return false;
        };
        let (_, d) = self.ray(s);
        n.dot(d) < 0.0
    }

    /// Is the mesh-space point `p` in front of the mesh's own faces (not
    /// hidden behind another part of it)?
    pub fn visible(&self, mesh: &EditableMesh, p: Vec3) -> bool {
        let w = self.world.transform_point3(p);
        let Some(s) = world_to_screen(self.cam, w, self.size) else {
            return false;
        };
        let (o, d) = self.ray(s);
        let t = (w - o).dot(d);
        match pick_face(mesh, self.world, (o, d)) {
            Some((_, hit)) => hit >= t - 1e-3 * t.abs().max(1.0) - 1e-3,
            None => true,
        }
    }
}

/// The face the world ray `ray` hits first, with the ray parameter.
pub fn pick_face(mesh: &EditableMesh, world: Affine3A, ray: (Vec3, Vec3)) -> Option<(u32, f32)> {
    let mut best: Option<(u32, f32)> = None;
    for f in 0..mesh.faces.len() {
        for t in mesh.face_triangles(f) {
            let [a, b, c] = t.map(|i| world.transform_point3(mesh.vertices[i as usize]));
            if let Some((hit, _)) = ray_triangle(ray.0, ray.1, a, b, c)
                && best.is_none_or(|(_, bt)| hit < bt)
            {
                best = Some((f as u32, hit));
            }
        }
    }
    best
}

/// Distance from `p` to the segment `a`–`b` (2D).
pub fn segment_distance(p: Vec2, a: Vec2, b: Vec2) -> (f32, f32) {
    let ab = b - a;
    let len2 = ab.length_squared();
    let t = if len2 > 1e-9 {
        ((p - a).dot(ab) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((a + ab * t).distance(p), t)
}

/// The element of kind `mode` under the cursor `at` (view pixels):
/// the nearest visible vertex or edge within [`PICK_PIXELS`], or the
/// first face the ray hits.
pub fn pick(
    mesh: &EditableMesh,
    mode: ElementMode,
    view: &MeshView<'_>,
    at: Vec2,
) -> Option<Element> {
    match mode {
        ElementMode::Face => {
            pick_face(mesh, view.world, view.ray(at)).map(|(f, _)| Element::Face(f))
        }
        ElementMode::Vertex => {
            let mut near: Vec<(f32, u32)> = used_vertices(mesh)
                .into_iter()
                .filter_map(|v| {
                    let s = view.project(mesh.vertices[v as usize])?;
                    let d = s.distance(at);
                    (d <= PICK_PIXELS).then_some((d, v))
                })
                .collect();
            near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            near.iter()
                .find(|(_, v)| view.visible(mesh, mesh.vertices[*v as usize]))
                .or(near.first())
                .map(|(_, v)| Element::Vertex(*v))
        }
        ElementMode::Edge => {
            let mut near: Vec<(f32, [u32; 2], Vec3)> = mesh
                .edges()
                .into_iter()
                .filter_map(|e| {
                    let (pa, pb) = (mesh.vertices[e[0] as usize], mesh.vertices[e[1] as usize]);
                    let (a, b) = (view.project(pa)?, view.project(pb)?);
                    let (d, t) = segment_distance(at, a, b);
                    (d <= PICK_PIXELS).then_some((d, e, pa.lerp(pb, t)))
                })
                .collect();
            near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            near.iter()
                .find(|(_, _, p)| view.visible(mesh, *p))
                .or(near.first())
                .map(|(_, e, _)| Element::Edge(*e))
        }
    }
}

/// The visible elements of kind `mode` inside the view-pixel box
/// `min`..`max` (vertices and edge/face centres).
pub fn in_box(
    mesh: &EditableMesh,
    mode: ElementMode,
    view: &MeshView<'_>,
    min: Vec2,
    max: Vec2,
) -> Vec<Element> {
    let inside = |p: Vec3| {
        view.project(p)
            .is_some_and(|s| s.x >= min.x && s.y >= min.y && s.x <= max.x && s.y <= max.y)
            && view.visible(mesh, p)
    };
    match mode {
        ElementMode::Vertex => used_vertices(mesh)
            .into_iter()
            .filter(|v| inside(mesh.vertices[*v as usize]))
            .map(Element::Vertex)
            .collect(),
        ElementMode::Edge => mesh
            .edges()
            .into_iter()
            .filter(|e| inside((mesh.vertices[e[0] as usize] + mesh.vertices[e[1] as usize]) * 0.5))
            .map(Element::Edge)
            .collect(),
        ElementMode::Face => (0..mesh.faces.len())
            .filter(|&f| view.front_facing(mesh, f) && inside(mesh.face_center(f)))
            .map(|f| Element::Face(f as u32))
            .collect(),
    }
}

/// Vertices that belong to at least one face, ascending.
pub fn used_vertices(mesh: &EditableMesh) -> Vec<u32> {
    let mut v: Vec<u32> = mesh
        .faces
        .iter()
        .flat_map(|f| f.vertices.iter().copied())
        .filter(|v| (*v as usize) < mesh.vertices.len())
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Adds `e` to the selection (`additive`: toggles it), or makes it the
/// whole selection.
pub fn select(selection: &mut MeshSelection, e: Element, additive: bool) {
    fn toggle<T: PartialEq + Copy>(list: &mut Vec<T>, x: T, additive: bool) {
        if !additive {
            list.clear();
            list.push(x);
        } else if let Some(i) = list.iter().position(|y| *y == x) {
            list.remove(i);
        } else {
            list.push(x);
        }
    }
    if !additive {
        *selection = MeshSelection::default();
    }
    match e {
        Element::Vertex(v) => toggle(&mut selection.vertices, v, additive),
        Element::Edge(ed) => toggle(&mut selection.edges, ed, additive),
        Element::Face(f) => toggle(&mut selection.faces, f, additive),
    }
}

/// Is `e` selected?
pub fn is_selected(selection: &MeshSelection, e: Element) -> bool {
    match e {
        Element::Vertex(v) => selection.vertices.contains(&v),
        Element::Edge(ed) => selection.edges.contains(&ed),
        Element::Face(f) => selection.faces.contains(&f),
    }
}

/// The selection carried over to another element mode, the way ProBuilder
/// converts it: faces to their edges or vertices, vertices to the edges
/// and faces they completely cover.
pub fn convert_selection(
    mesh: &EditableMesh,
    selection: &MeshSelection,
    mode: ElementMode,
) -> MeshSelection {
    let verts = selection.moved_vertices(mesh);
    let covered = |vs: &[u32]| vs.iter().all(|v| verts.binary_search(v).is_ok());
    match mode {
        ElementMode::Vertex => MeshSelection::vertices(verts.clone()),
        ElementMode::Edge => {
            let mut edges: Vec<[u32; 2]> = if !selection.faces.is_empty() {
                selection
                    .faces
                    .iter()
                    .filter_map(|f| mesh.faces.get(*f as usize))
                    .flat_map(|f| f.edges().map(|(a, b)| [a.min(b), a.max(b)]))
                    .collect()
            } else if !selection.edges.is_empty() {
                selection.edges.clone()
            } else {
                mesh.edges().into_iter().filter(|e| covered(e)).collect()
            };
            edges.sort_unstable();
            edges.dedup();
            MeshSelection::edges(edges)
        }
        ElementMode::Face => {
            if !selection.faces.is_empty() {
                return MeshSelection::faces(selection.faces.clone());
            }
            MeshSelection::faces(
                (0..mesh.faces.len() as u32)
                    .filter(|f| covered(&mesh.faces[*f as usize].vertices))
                    .collect(),
            )
        }
    }
}

/// Every element of kind `mode`.
pub fn select_all(mesh: &EditableMesh, mode: ElementMode) -> MeshSelection {
    match mode {
        ElementMode::Vertex => MeshSelection::vertices(used_vertices(mesh)),
        ElementMode::Edge => MeshSelection::edges(mesh.edges()),
        ElementMode::Face => MeshSelection::faces((0..mesh.faces.len() as u32).collect()),
    }
}

/// Mesh-space centre of the selected elements' vertices.
pub fn selection_center(mesh: &EditableMesh, selection: &MeshSelection) -> Option<Vec3> {
    let v = selection.moved_vertices(mesh);
    if v.is_empty() {
        return None;
    }
    Some(v.iter().map(|i| mesh.vertices[*i as usize]).sum::<Vec3>() / v.len() as f32)
}

/// Positions of `vertices` after the world-space change `delta` (from the
/// gizmo) of an object whose world matrix is `world`.
pub fn moved_positions(
    mesh: &EditableMesh,
    vertices: &[u32],
    world: Affine3A,
    delta: Affine3A,
) -> Vec<Vec3> {
    let local = world.inverse() * delta * world;
    vertices
        .iter()
        .map(|v| local.transform_point3(mesh.vertices[*v as usize]))
        .collect()
}

// ------------------------------------------------------------------- gizmo

fn world_of(core: &EditorCore, id: EntityId) -> Affine3A {
    core.active_world().global_transform(id).0
}

/// The gizmo over the selected elements (the move, rotate or scale tool;
/// the resize tool scales).
pub fn gizmo(core: &EditorCore, ui: &UiState, cam: &CameraDesc, size: Vec2) -> Option<Gizmo> {
    let s = ui.mesh.session.as_ref()?;
    if let Some(d) = &s.drag {
        // The handles follow the drag.
        let mut g = d.gizmo.gizmo;
        let mesh = core.editable_mesh(s.id)?;
        let c = selection_center(&mesh, &MeshSelection::vertices(d.vertices.clone()))?;
        g.origin = d.world.transform_point3(c);
        return Some(g);
    }
    let mesh = core.editable_mesh(s.id)?;
    let center = selection_center(&mesh, &s.selection)?;
    let world = world_of(core, s.id);
    let rotation = match ui.gizmo_space {
        GizmoSpace::Local => Transform::from_affine(&world).rotation,
        GizmoSpace::World => Quat::IDENTITY,
    };
    let mode = match ui.gizmo_mode {
        GizmoMode::Resize => GizmoMode::Scale,
        m => m,
    };
    Some(
        Gizmo::with_space(
            mode,
            ui.gizmo_space,
            world.transform_point3(center),
            rotation,
            cam,
            size,
        )
        .with_handle_scale(ui.prefs.handle_scale),
    )
}

// ------------------------------------------------------------------- input

/// Scene-view input while editing a mesh: hover, click and box selection
/// of elements, and gizmo drags of the selection (Shift+drag extrudes
/// faces or open edges first). Returns `true` while a session is active,
/// so the object tools leave the pointer alone.
#[allow(clippy::too_many_arguments)]
pub fn input(
    core: &mut EditorCore,
    ui: &mut UiState,
    response: &egui::Response,
    cam: &CameraDesc,
    size: Vec2,
    rect: Rect,
    pointer: Option<Pos2>,
    modifiers: egui::Modifiers,
    press_ok: bool,
) -> bool {
    let Some(id) = editing(ui) else {
        return false;
    };
    let Some(mesh) = core.editable_mesh(id) else {
        return true;
    };
    let to_local = |p: Pos2| Vec2::new(p.x - rect.min.x, p.y - rect.min.y);
    let view = MeshView {
        cam,
        size,
        world: world_of(core, id),
    };
    let ctx = &response.ctx;
    let (primary_down, press_origin) =
        ctx.input(|i| (i.pointer.primary_down(), i.pointer.press_origin()));
    let snapping = ui.prefs.snap != modifiers.command;
    // ---- A drag in progress.
    if ui.mesh.session.as_ref().is_some_and(|s| s.drag.is_some()) {
        if let Some(p) = pointer {
            follow_drag(core, ui, cam, size, to_local(p), snapping);
        }
        if !primary_down {
            if let Some(s) = ui.mesh.session.as_mut() {
                s.drag = None;
                s.press_axis = None;
            }
            if core.is_editing() {
                core.end_edit();
            }
        }
        return true;
    }
    let g = gizmo(core, ui, cam, size);
    let Some(s) = ui.mesh.session.as_mut() else {
        return true;
    };
    s.hover_axis = None;
    s.hover = None;
    if s.marquee.is_none()
        && let Some(p) = pointer
        && response.hovered()
    {
        let lp = to_local(p);
        s.hover_axis = g.and_then(|g| g.hit(cam, size, lp));
        if s.hover_axis.is_none() {
            s.hover = pick(&mesh, s.mode, &view, lp);
        }
    }
    if ctx.input(|i| i.pointer.primary_pressed()) && press_ok && response.hovered() {
        s.press_axis = s.hover_axis;
    }
    // ---- Start a drag: a gizmo handle, else a box selection.
    if press_ok && response.drag_started_by(egui::PointerButton::Primary) {
        let start = press_origin.or(pointer);
        let axis = s.press_axis.or(s.hover_axis);
        match (axis, g, start) {
            (Some(axis), Some(g), Some(p)) => {
                begin_drag(core, ui, g, axis, cam, size, to_local(p), modifiers.shift);
            }
            (None, _, Some(p)) => {
                s.marquee = Some((p, p, modifiers.shift || modifiers.command));
            }
            _ => {}
        }
        return true;
    }
    // ---- Box selection.
    if let Some((a, _, additive)) = s.marquee {
        let b = pointer.unwrap_or(a);
        s.marquee = Some((a, b, additive));
        if !primary_down {
            s.marquee = None;
            let (lo, hi) = (to_local(a).min(to_local(b)), to_local(a).max(to_local(b)));
            let found = in_box(&mesh, s.mode, &view, lo, hi);
            if !additive {
                s.selection = MeshSelection::default();
            }
            for e in found {
                if !is_selected(&s.selection, e) {
                    select(&mut s.selection, e, true);
                }
            }
        }
        return true;
    }
    // ---- Click: select the element under the cursor.
    if press_ok && response.clicked_by(egui::PointerButton::Primary) && s.hover_axis.is_none() {
        let additive = modifiers.shift || modifiers.command;
        match s.hover {
            Some(e) => select(&mut s.selection, e, additive),
            None if !additive => s.selection = MeshSelection::default(),
            None => {}
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn begin_drag(
    core: &mut EditorCore,
    ui: &mut UiState,
    g: Gizmo,
    axis: Axis,
    cam: &CameraDesc,
    size: Vec2,
    at: Vec2,
    shift: bool,
) {
    let Some(s) = ui.mesh.session.as_ref() else {
        return;
    };
    let id = s.id;
    let Some(current) = core.editable_mesh(id) else {
        return;
    };
    let mut mesh = (*current).clone();
    let mut selection = s.selection.clone();
    let mode = s.mode;
    let world = world_of(core, id);
    // Shift+drag with the move tool pulls out new geometry first.
    let extrude = shift && g.mode == GizmoMode::Translate;
    let label = if extrude {
        let op = match mode {
            ElementMode::Face if !selection.faces.is_empty() => Some(MeshOp::Extrude {
                faces: selection.faces.clone(),
                distance: 0.0,
            }),
            ElementMode::Edge if !selection.edges.is_empty() => Some(MeshOp::ExtrudeEdges {
                edges: selection.edges.clone(),
                distance: 0.0,
            }),
            _ => None,
        };
        match op.map(|op| crate::core::mesh_edit::apply(&mut mesh, &op)) {
            Some(Ok(sel)) => {
                selection = sel;
                "Extrude"
            }
            Some(Err(e)) => {
                ui.error(format!("Cannot extrude: {e}"));
                return;
            }
            None => {
                ui.status("Shift+drag extrudes selected faces, or open edges in edge mode");
                return;
            }
        }
    } else {
        match g.mode {
            GizmoMode::Rotate => "Rotate mesh elements",
            GizmoMode::Scale | GizmoMode::Resize => "Scale mesh elements",
            GizmoMode::Translate => "Move mesh elements",
        }
    };
    let vertices = selection.moved_vertices(&mesh);
    if vertices.is_empty() {
        return;
    }
    let start = Transform {
        translation: g.origin,
        rotation: g.rotation,
        scale: Vec3::ONE,
    };
    let ray = screen_ray(cam, at, size);
    let snap = Snap {
        translate: ui.prefs.snap_translate,
        rotate_degrees: ui.prefs.snap_rotate,
        scale: ui.prefs.snap_scale,
    };
    let Some(drag) = GizmoDrag::begin(
        g,
        axis,
        start,
        start.to_affine(),
        Affine3A::IDENTITY,
        ray,
        at,
    ) else {
        return;
    };
    core.begin_edit(label);
    if let Some(s) = ui.mesh.session.as_mut() {
        s.selection = selection;
        s.drag = Some(ElementDrag {
            gizmo: drag.with_snap(snap).with_screen_axis(cam, size),
            start: mesh,
            vertices,
            world,
        });
    }
}

fn follow_drag(
    core: &mut EditorCore,
    ui: &mut UiState,
    cam: &CameraDesc,
    size: Vec2,
    at: Vec2,
    snap: bool,
) {
    let Some(s) = ui.mesh.session.as_ref() else {
        return;
    };
    let Some(d) = &s.drag else {
        return;
    };
    let id = s.id;
    let ray = screen_ray(cam, at, size);
    let now = d.gizmo.update(ray, at, snap).to_affine();
    let delta = now * d.gizmo.start_world.inverse();
    let positions = moved_positions(&d.start, &d.vertices, d.world, delta);
    let mut mesh = d.start.clone();
    for (v, p) in d.vertices.iter().zip(&positions) {
        if !p.is_finite() {
            return;
        }
        mesh.vertices[*v as usize] = *p;
    }
    if core
        .editable_mesh(id)
        .is_some_and(|current| *current == mesh)
    {
        return;
    }
    // A drag through a flat or inverted shape is fine: only an invalid
    // mesh (never produced by moving vertices) is skipped.
    let _ = crate::core::mesh_edit::store(&mut core.world, id, mesh);
}

// ----------------------------------------------------------------- drawing

/// Draws the edited mesh's wireframe, the selection and the element under
/// the cursor, and the box selection.
pub fn draw(
    painter: &egui::Painter,
    core: &EditorCore,
    ui: &UiState,
    cam: &CameraDesc,
    rect: Rect,
) {
    let Some(s) = &ui.mesh.session else {
        return;
    };
    let Some(mesh) = core.editable_mesh(s.id) else {
        return;
    };
    let size = Vec2::new(rect.width(), rect.height());
    let view = MeshView {
        cam,
        size,
        world: world_of(core, s.id),
    };
    let offset = rect.min.to_vec2();
    let screen: Vec<Option<Pos2>> = mesh
        .vertices
        .iter()
        .map(|p| view.project(*p).map(|s| Pos2::new(s.x, s.y) + offset))
        .collect();
    let front: Vec<bool> = (0..mesh.faces.len())
        .map(|f| view.front_facing(&mesh, f))
        .collect();
    let accent = Color32::from_rgb(255, 150, 40);
    let hover_color = Color32::from_rgb(255, 225, 90);
    let fill_face = |f: usize, color: Color32| {
        let mut m = egui::Mesh::default();
        for t in mesh.face_triangles(f) {
            let pts: Option<Vec<Pos2>> = t.iter().map(|i| screen[*i as usize]).collect();
            if let Some(pts) = pts {
                let base = m.vertices.len() as u32;
                for p in pts {
                    m.colored_vertex(p, color);
                }
                m.add_triangle(base, base + 1, base + 2);
            }
        }
        painter.add(egui::Shape::mesh(m));
    };
    // Faces first, lines and dots over them.
    for &f in &s.selection.faces {
        if (f as usize) < mesh.faces.len() {
            fill_face(f as usize, accent.gamma_multiply(0.35));
        }
    }
    if let Some(Element::Face(f)) = s.hover
        && (f as usize) < mesh.faces.len()
    {
        fill_face(f as usize, hover_color.gamma_multiply(0.25));
    }
    // The wireframe: edges of faces turned to the camera bright, the
    // others faint.
    let mut edge_front: std::collections::BTreeMap<[u32; 2], bool> = Default::default();
    for (fi, face) in mesh.faces.iter().enumerate() {
        for (a, b) in face.edges() {
            let e = [a.min(b), a.max(b)];
            let v = edge_front.entry(e).or_insert(false);
            *v |= front.get(fi).copied().unwrap_or(false);
        }
    }
    let line = |e: [u32; 2], stroke: Stroke| {
        if let (Some(Some(a)), Some(Some(b))) =
            (screen.get(e[0] as usize), screen.get(e[1] as usize))
        {
            painter.line_segment([*a, *b], stroke);
        }
    };
    for (e, f) in &edge_front {
        let stroke = if *f {
            Stroke::new(1.2, Color32::from_white_alpha(170))
        } else {
            Stroke::new(1.0, Color32::from_white_alpha(40))
        };
        line(*e, stroke);
    }
    for f in &s.selection.faces {
        if let Some(face) = mesh.faces.get(*f as usize) {
            for (a, b) in face.edges() {
                line([a, b], Stroke::new(2.0, accent));
            }
        }
    }
    for e in &s.selection.edges {
        line(*e, Stroke::new(3.0, accent));
    }
    if let Some(Element::Edge(e)) = s.hover {
        line(e, Stroke::new(3.0, hover_color));
    }
    if s.mode == ElementMode::Vertex || !s.selection.vertices.is_empty() {
        for v in used_vertices(&mesh) {
            let Some(Some(p)) = screen.get(v as usize) else {
                continue;
            };
            let selected = s.selection.vertices.contains(&v);
            let hovered = s.hover == Some(Element::Vertex(v));
            let (r, color) = if hovered {
                (5.0, hover_color)
            } else if selected {
                (4.5, accent)
            } else {
                (3.0, Color32::from_white_alpha(200))
            };
            if s.mode == ElementMode::Vertex || selected {
                painter.circle(*p, r, color, Stroke::new(1.0, Color32::BLACK));
            }
        }
    }
    if let Some((a, b, _)) = s.marquee {
        let r = Rect::from_two_pos(a, b);
        painter.rect(
            r,
            2.0,
            PALETTE.accent.gamma_multiply(0.12),
            Stroke::new(1.0, PALETTE.accent),
            egui::StrokeKind::Inside,
        );
    }
    if s.drag.is_some()
        && let Some(c) = selection_center(&mesh, &s.selection)
        && let Some(p) = view.project(c)
    {
        let text = match ui.gizmo_mode {
            GizmoMode::Translate => {
                let w = view.world.transform_point3(c);
                format!("{:.2}, {:.2}, {:.2}", w.x, w.y, w.z)
            }
            _ => String::new(),
        };
        if !text.is_empty() {
            painter.text(
                Pos2::new(p.x, p.y) + offset + egui::vec2(16.0, 16.0),
                Align2::LEFT_TOP,
                text,
                FontId::monospace(12.0),
                Color32::WHITE,
            );
        }
    }
}

// ----------------------------------------------------------------- toolbar

/// The floating mesh toolbar over the top left of the view: element
/// modes, the operations of the current mode with their amounts, and Done.
pub fn toolbar(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, rect: Rect) {
    let Some(s) = &ui.mesh.session else {
        return;
    };
    let mode = s.mode;
    let id = s.id;
    let summary = selection_summary(&s.selection);
    let name = core.active_world().name(id);
    let mut run: Option<MeshCmd> = None;
    let (mut extrude, mut inset, mut bevel) = (ui.mesh.extrude, ui.mesh.inset, ui.mesh.bevel);
    let enabled: Vec<MeshCmd> = MeshCmd::ALL
        .into_iter()
        .filter(|c| c.enabled(core, ui))
        .collect();
    egui::Area::new(egui::Id::unique("mesh_edit_toolbar"))
        .order(egui::Order::Foreground)
        // Below the view's badges; in the quad layout `rect` is the pane
        // beside the active one, whose only badge is its name.
        .fixed_pos(rect.left_top() + egui::vec2(8.0, if ui.quad.shown { 28.0 } else { 72.0 }))
        .show(ctx, |a| {
            super::viewport::overlay_frame().show(a, |a| {
                a.set_max_width(210.0);
                a.horizontal(|a| {
                    a.label(
                        RichText::new(format!("{}  {name}", icons::POLYGON))
                            .strong()
                            .color(PALETTE.text),
                    );
                });
                a.horizontal(|a| {
                    for (i, m) in ElementMode::ALL.iter().enumerate() {
                        let on = *m == mode;
                        if a
                            .selectable_label(on, m.label())
                            .on_hover_text(format!("{} mode ({})", m.label(), i + 1))
                            .clicked()
                        {
                            run = Some(MeshCmd::Mode(*m));
                        }
                    }
                });
                a.label(RichText::new(summary).small().color(PALETTE.text_dim));
                let amount = |a: &mut egui::Ui, v: &mut f32, max: f32| {
                    a.add(
                        egui::DragValue::new(v)
                            .speed(0.01)
                            .range(0.001..=max)
                            .suffix(" m")
                            .max_decimals(3),
                    );
                };
                let mut button = |a: &mut egui::Ui, cmd: MeshCmd, tip: &str| {
                    if a.add_enabled(enabled.contains(&cmd), egui::Button::new(cmd.short_label()))
                        .on_hover_text(tip)
                        .on_disabled_hover_text(cmd.needs())
                        .clicked()
                    {
                        run = Some(cmd);
                    }
                };
                match mode {
                    ElementMode::Face => {
                        a.horizontal(|a| {
                            button(a, MeshCmd::Extrude, "Pull the faces out as a region (Shift+drag a handle does it by hand)");
                            amount(a, &mut extrude, 100.0);
                        });
                        a.horizontal(|a| {
                            button(a, MeshCmd::Inset, "A smaller face inside each face, ringed by new faces");
                            amount(a, &mut inset, 100.0);
                        });
                        a.horizontal_wrapped(|a| {
                            button(a, MeshCmd::Subdivide, "Split each face into quads");
                            button(a, MeshCmd::Flip, "Turn the faces around");
                            button(a, MeshCmd::DeleteFaces, "Delete the faces (Delete)");
                        });
                    }
                    ElementMode::Edge => {
                        a.horizontal(|a| {
                            button(a, MeshCmd::Bevel, "Cut the edges off with a chamfer");
                            amount(a, &mut bevel, 10.0);
                        });
                        a.horizontal(|a| {
                            button(a, MeshCmd::Extrude, "Pull open (border) edges out into new faces");
                            amount(a, &mut extrude, 100.0);
                        });
                        a.horizontal_wrapped(|a| {
                            button(a, MeshCmd::LoopCut, "Cut a loop through the quads across the edge");
                            button(a, MeshCmd::Subdivide, "Split the edges at their middle");
                        });
                    }
                    ElementMode::Vertex => {
                        a.horizontal_wrapped(|a| {
                            button(a, MeshCmd::Merge, "Merge the vertices into one at their centre");
                            button(a, MeshCmd::Weld, "Weld vertices closer than 1 cm");
                        });
                    }
                }
                a.separator();
                if a
                    .button(format!("{}  Done", icons::CHECK))
                    .on_hover_text("Leave mesh editing (Esc)")
                    .clicked()
                {
                    run = Some(MeshCmd::Edit);
                }
            });
        });
    ui.mesh.extrude = extrude;
    ui.mesh.inset = inset;
    ui.mesh.bevel = bevel;
    if let Some(cmd) = run {
        cmd.run(core, ui);
    }
}

fn selection_summary(s: &MeshSelection) -> String {
    let mut parts = Vec::new();
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    if !s.vertices.is_empty() {
        parts.push(plural(s.vertices.len(), "vertex", "vertices"));
    }
    if !s.edges.is_empty() {
        parts.push(plural(s.edges.len(), "edge", "edges"));
    }
    if !s.faces.is_empty() {
        parts.push(plural(s.faces.len(), "face", "faces"));
    }
    if parts.is_empty() {
        "Nothing selected: click or drag a box".into()
    } else {
        format!("{} selected", parts.join(", "))
    }
}

/// The context menu of the scene view while editing a mesh.
pub fn context_menu(m: &mut egui::Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Some(mode) = ui.mesh.session.as_ref().map(|s| s.mode) else {
        return;
    };
    let cmds: &[MeshCmd] = match mode {
        ElementMode::Face => &[
            MeshCmd::Extrude,
            MeshCmd::Inset,
            MeshCmd::Subdivide,
            MeshCmd::Flip,
            MeshCmd::DeleteFaces,
        ],
        ElementMode::Edge => &[
            MeshCmd::Bevel,
            MeshCmd::Extrude,
            MeshCmd::LoopCut,
            MeshCmd::Subdivide,
        ],
        ElementMode::Vertex => &[MeshCmd::Merge, MeshCmd::Weld],
    };
    for c in cmds {
        super::commands::menu_item(m, Command::Mesh(*c), core, ui);
    }
    m.separator();
    for c in [
        MeshCmd::Mode(ElementMode::Vertex),
        MeshCmd::Mode(ElementMode::Edge),
        MeshCmd::Mode(ElementMode::Face),
        MeshCmd::SelectAll,
        MeshCmd::Edit,
    ] {
        super::commands::menu_item(m, Command::Mesh(c), core, ui);
    }
}

/// The scene-view toolbar's Draw and Edit Mesh buttons (a right click on
/// Draw picks the shape).
pub fn toolbar_buttons(a: &mut egui::Ui, core: &mut EditorCore, ui: &mut UiState) {
    let ctx = a.ctx().clone();
    let last = ui.draw.shape.unwrap_or(ui.draw.last);
    let draw_cmd = Command::Mesh(MeshCmd::Draw(last));
    let tip = draw_cmd.tip(
        &ctx,
        &format!(
            "Draw a {}: drag a footprint, pull the height, click (right-click for other shapes)",
            last.label().to_lowercase()
        ),
    );
    let r = super::widgets::icon_toggle(a, ui.draw.shape.is_some(), icons::PENCIL_SIMPLE, &tip);
    if r.clicked() {
        match ui.draw.shape {
            Some(s) => super::draw_tool::toggle(core, ui, s),
            None => super::commands::run(draw_cmd, &ctx, core, ui),
        }
    }
    r.context_menu(|m| {
        for s in DrawShape::ALL {
            super::commands::menu_item(m, Command::Mesh(MeshCmd::Draw(s)), core, ui);
        }
    });
    let editing = ui.mesh.session.is_some();
    let can = MeshCmd::Edit.enabled(core, ui);
    let tip = Command::Mesh(MeshCmd::Edit).tip(
        &ctx,
        "Edit mesh: pick and move vertices, edges and faces of the selected piece (converts blockout pieces and shapes)",
    );
    a.add_enabled_ui(can, |a| {
        if super::widgets::icon_toggle(a, editing, icons::POLYGON, &tip).clicked() {
            MeshCmd::Edit.run(core, ui);
        }
    });
}

/// The mesh entries of an object's context menu (hierarchy and scene
/// view): Edit Mesh, Convert, and the booleans for two objects. Nothing
/// when the selection has no mesh to edit.
pub fn object_menu(m: &mut egui::Ui, core: &mut EditorCore, ui: &mut UiState) {
    let edit = MeshCmd::Edit.enabled(core, ui);
    let boolean = MeshCmd::Boolean(BooleanOp::Subtract).enabled(core, ui);
    if !edit && !boolean {
        return;
    }
    m.separator();
    if edit {
        super::commands::menu_item(m, Command::Mesh(MeshCmd::Edit), core, ui);
        if MeshCmd::Convert.enabled(core, ui) {
            super::commands::menu_item(m, Command::Mesh(MeshCmd::Convert), core, ui);
        }
    }
    if boolean {
        for op in BooleanOp::ALL {
            super::commands::menu_item(m, Command::Mesh(MeshCmd::Boolean(op)), core, ui);
        }
    }
}

/// Keys of mesh edit mode (not in the keymap: they mean something else
/// outside it): 1 / 2 / 3 element modes, Delete or Backspace deletes
/// faces, Ctrl+A selects every element, Esc leaves. Called before the
/// keymap's shortcuts while the scene has the keyboard.
pub fn handle_keys(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    if ui.mesh.session.is_none() {
        return;
    }
    use egui::{Key, Modifiers};
    let mut fire = Vec::new();
    ctx.input_mut(|i| {
        let keys = [
            (
                Modifiers::NONE,
                Key::Num1,
                MeshCmd::Mode(ElementMode::Vertex),
            ),
            (Modifiers::NONE, Key::Num2, MeshCmd::Mode(ElementMode::Edge)),
            (Modifiers::NONE, Key::Num3, MeshCmd::Mode(ElementMode::Face)),
            (Modifiers::NONE, Key::Delete, MeshCmd::DeleteFaces),
            (Modifiers::NONE, Key::Backspace, MeshCmd::DeleteFaces),
            (Modifiers::COMMAND, Key::A, MeshCmd::SelectAll),
            (Modifiers::NONE, Key::Escape, MeshCmd::Edit),
        ];
        for (m, k, cmd) in keys {
            if i.consume_key(m, k) {
                fire.push(cmd);
            }
        }
    });
    for cmd in fire {
        if core.is_editing() && cmd.edits_scene() {
            continue;
        }
        if cmd.enabled(core, ui) {
            cmd.run(core, ui);
        } else if cmd == MeshCmd::DeleteFaces {
            ui.status("Delete removes faces: switch to face mode (3) and select some");
        }
    }
}

// ---------------------------------------------------------------- commands

/// Mesh commands (one [`Command::Mesh`] each).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshCmd {
    /// Enter or leave mesh edit mode on the selection.
    Edit,
    /// Convert the selection to an editable mesh.
    Convert,
    /// Pick vertices, edges or faces.
    Mode(ElementMode),
    /// Extrude the selected faces (or open edges).
    Extrude,
    /// Inset the selected faces.
    Inset,
    /// Bevel the selected edges.
    Bevel,
    /// Subdivide the selected faces (or edges).
    Subdivide,
    /// Cut a loop across the selected edge.
    LoopCut,
    /// Merge the selected vertices.
    Merge,
    /// Weld the selected vertices (or the whole mesh).
    Weld,
    /// Delete the selected faces.
    DeleteFaces,
    /// Flip the selected faces.
    Flip,
    /// Select every element of the current mode.
    SelectAll,
    /// Boolean of the two selected objects: the first selected is kept,
    /// the last selected (the active one) cuts or joins it.
    Boolean(BooleanOp),
    /// Draw a new shape in the scene view (see `gui::draw_tool`).
    Draw(DrawShape),
}

impl MeshCmd {
    /// Every mesh command, in palette order.
    pub const ALL: [MeshCmd; 24] = [
        MeshCmd::Edit,
        MeshCmd::Convert,
        MeshCmd::Mode(ElementMode::Vertex),
        MeshCmd::Mode(ElementMode::Edge),
        MeshCmd::Mode(ElementMode::Face),
        MeshCmd::Extrude,
        MeshCmd::Inset,
        MeshCmd::Bevel,
        MeshCmd::Subdivide,
        MeshCmd::LoopCut,
        MeshCmd::Merge,
        MeshCmd::Weld,
        MeshCmd::DeleteFaces,
        MeshCmd::Flip,
        MeshCmd::SelectAll,
        MeshCmd::Boolean(BooleanOp::Subtract),
        MeshCmd::Boolean(BooleanOp::Union),
        MeshCmd::Boolean(BooleanOp::Intersect),
        MeshCmd::Draw(DrawShape::Box),
        MeshCmd::Draw(DrawShape::Wall),
        MeshCmd::Draw(DrawShape::Platform),
        MeshCmd::Draw(DrawShape::Ramp),
        MeshCmd::Draw(DrawShape::Stairs),
        MeshCmd::Draw(DrawShape::Cylinder),
    ];

    /// The menu label.
    pub fn label(self) -> &'static str {
        match self {
            MeshCmd::Edit => "Edit Mesh (Vertices, Edges, Faces)",
            MeshCmd::Convert => "Convert to Editable Mesh",
            MeshCmd::Mode(ElementMode::Vertex) => "Mesh: Vertex Mode",
            MeshCmd::Mode(ElementMode::Edge) => "Mesh: Edge Mode",
            MeshCmd::Mode(ElementMode::Face) => "Mesh: Face Mode",
            MeshCmd::Extrude => "Mesh: Extrude",
            MeshCmd::Inset => "Mesh: Inset Faces",
            MeshCmd::Bevel => "Mesh: Bevel Edges",
            MeshCmd::Subdivide => "Mesh: Subdivide",
            MeshCmd::LoopCut => "Mesh: Loop Cut",
            MeshCmd::Merge => "Mesh: Merge Vertices",
            MeshCmd::Weld => "Mesh: Weld Vertices",
            MeshCmd::DeleteFaces => "Mesh: Delete Faces",
            MeshCmd::Flip => "Mesh: Flip Normals",
            MeshCmd::SelectAll => "Mesh: Select All Elements",
            MeshCmd::Boolean(BooleanOp::Subtract) => "Boolean: Subtract Active from First",
            MeshCmd::Boolean(BooleanOp::Union) => "Boolean: Union",
            MeshCmd::Boolean(BooleanOp::Intersect) => "Boolean: Intersect",
            MeshCmd::Draw(DrawShape::Box) => "Draw Box",
            MeshCmd::Draw(DrawShape::Wall) => "Draw Wall",
            MeshCmd::Draw(DrawShape::Platform) => "Draw Platform",
            MeshCmd::Draw(DrawShape::Ramp) => "Draw Ramp",
            MeshCmd::Draw(DrawShape::Stairs) => "Draw Stairs",
            MeshCmd::Draw(DrawShape::Cylinder) => "Draw Cylinder",
        }
    }

    /// The short toolbar label.
    pub fn short_label(self) -> &'static str {
        match self {
            MeshCmd::Extrude => "Extrude",
            MeshCmd::Inset => "Inset",
            MeshCmd::Bevel => "Bevel",
            MeshCmd::Subdivide => "Subdivide",
            MeshCmd::LoopCut => "Loop cut",
            MeshCmd::Merge => "Merge",
            MeshCmd::Weld => "Weld",
            MeshCmd::DeleteFaces => "Delete",
            MeshCmd::Flip => "Flip",
            MeshCmd::SelectAll => "All",
            _ => self.label(),
        }
    }

    /// The stable keymap id.
    pub fn id(self) -> String {
        match self {
            MeshCmd::Edit => "edit_mesh".into(),
            MeshCmd::Convert => "convert_to_editable_mesh".into(),
            MeshCmd::Mode(m) => format!("mesh_{}_mode", m.label().to_ascii_lowercase()),
            MeshCmd::Extrude => "mesh_extrude".into(),
            MeshCmd::Inset => "mesh_inset".into(),
            MeshCmd::Bevel => "mesh_bevel".into(),
            MeshCmd::Subdivide => "mesh_subdivide".into(),
            MeshCmd::LoopCut => "mesh_loop_cut".into(),
            MeshCmd::Merge => "mesh_merge".into(),
            MeshCmd::Weld => "mesh_weld".into(),
            MeshCmd::DeleteFaces => "mesh_delete_faces".into(),
            MeshCmd::Flip => "mesh_flip".into(),
            MeshCmd::SelectAll => "mesh_select_all".into(),
            MeshCmd::Boolean(op) => format!("boolean_{}", op.label().to_ascii_lowercase()),
            MeshCmd::Draw(s) => format!("draw_{}", s.label().to_ascii_lowercase()),
        }
    }

    /// The menu icon.
    pub fn icon(self) -> &'static str {
        match self {
            MeshCmd::Edit | MeshCmd::Mode(_) | MeshCmd::SelectAll => icons::POLYGON,
            MeshCmd::Convert => icons::CUBE,
            MeshCmd::Extrude | MeshCmd::Inset => icons::ARROW_UP,
            MeshCmd::Bevel => icons::HEXAGON,
            MeshCmd::LoopCut | MeshCmd::Subdivide => icons::GRID_FOUR,
            MeshCmd::Merge | MeshCmd::Weld => icons::MAGNET,
            MeshCmd::DeleteFaces => icons::TRASH,
            MeshCmd::Flip => icons::ARROWS_CLOCKWISE,
            MeshCmd::Boolean(_) => icons::CIRCLE_HALF,
            MeshCmd::Draw(_) => icons::PENCIL_SIMPLE,
        }
    }

    /// The keymap shortcut (the element keys of edit mode are handled by
    /// [`handle_keys`] instead: 1..3 go to saved views outside it).
    pub fn shortcut(self) -> Option<egui::KeyboardShortcut> {
        match self {
            MeshCmd::Edit => Some(egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::E,
            )),
            MeshCmd::Draw(DrawShape::Box) => Some(egui::KeyboardShortcut::new(
                egui::Modifiers::SHIFT,
                egui::Key::D,
            )),
            _ => None,
        }
    }

    /// What the command needs (the disabled tooltip).
    pub fn needs(self) -> &'static str {
        match self {
            MeshCmd::Edit | MeshCmd::Convert => {
                "Select one blockout piece, built-in shape or editable mesh (not while playing)"
            }
            MeshCmd::Extrude => "Select faces, or open edges in edge mode",
            MeshCmd::Inset | MeshCmd::Flip | MeshCmd::DeleteFaces => "Select faces (face mode)",
            MeshCmd::Bevel | MeshCmd::LoopCut => "Select edges (edge mode)",
            MeshCmd::Subdivide => "Select faces or edges",
            MeshCmd::Merge => "Select two or more vertices (vertex mode)",
            MeshCmd::Weld | MeshCmd::Mode(_) | MeshCmd::SelectAll => "Edit a mesh first",
            MeshCmd::Boolean(_) => {
                "Select two objects: the one to keep first, then the one that cuts or joins it"
            }
            MeshCmd::Draw(_) => "Not while playing",
        }
    }

    /// Does the command record an undo step?
    pub fn edits_scene(self) -> bool {
        !matches!(
            self,
            MeshCmd::Edit | MeshCmd::Mode(_) | MeshCmd::SelectAll | MeshCmd::Draw(_)
        )
    }

    /// Can the command run, as far as the scene alone tells (the element
    /// operations also need a selection in edit mode: [`MeshCmd::enabled`]).
    pub fn enabled_core(self, core: &EditorCore) -> bool {
        if core.is_playing() {
            return false;
        }
        let one = |f: &dyn Fn(EntityId) -> bool| {
            core.selection.len() == 1 && core.selection.primary().is_some_and(f)
        };
        match self {
            MeshCmd::Edit => one(&|id| core.can_edit_mesh(id).is_ok()),
            MeshCmd::Convert => {
                one(&|id| core.editable_mesh(id).is_none() && core.can_edit_mesh(id).is_ok())
            }
            MeshCmd::Boolean(_) => {
                let ids = core.selection.ids();
                ids.len() == 2 && ids.iter().all(|id| core.can_edit_mesh(*id).is_ok())
            }
            _ => true,
        }
    }

    /// Can the command run now?
    pub fn enabled(self, core: &EditorCore, ui: &UiState) -> bool {
        if core.is_playing() {
            return false;
        }
        let session = ui.mesh.session.as_ref();
        let sel = session.map(|s| &s.selection);
        let faces = sel.is_some_and(|s| !s.faces.is_empty());
        let edges = sel.is_some_and(|s| !s.edges.is_empty());
        match self {
            MeshCmd::Edit | MeshCmd::Convert | MeshCmd::Boolean(_) => {
                (session.is_some() && self == MeshCmd::Edit) || self.enabled_core(core)
            }
            MeshCmd::Mode(_) | MeshCmd::SelectAll | MeshCmd::Weld => session.is_some(),
            MeshCmd::Extrude => faces || edges,
            MeshCmd::Inset | MeshCmd::Flip | MeshCmd::DeleteFaces => faces,
            MeshCmd::Bevel => edges,
            MeshCmd::LoopCut => sel.is_some_and(|s| s.edges.len() == 1),
            MeshCmd::Subdivide => faces || edges,
            MeshCmd::Merge => sel.is_some_and(|s| s.vertices.len() >= 2),
            MeshCmd::Draw(_) => true,
        }
    }

    /// Runs the command.
    pub fn run(self, core: &mut EditorCore, ui: &mut UiState) {
        match self {
            MeshCmd::Edit => {
                if ui.mesh.session.is_some() {
                    exit(core, ui);
                    ui.status("Mesh editing done");
                } else if let Some(id) = core.selection.primary() {
                    enter(core, ui, id);
                }
            }
            MeshCmd::Convert => {
                if let Some(id) = core.selection.primary() {
                    let name = core.active_world().name(id);
                    ui.report(core.convert_to_editable_mesh(id), |_| {
                        format!("{name} is an editable mesh now: Ctrl+E edits its vertices, edges and faces")
                    });
                }
            }
            MeshCmd::Mode(m) => {
                let Some(id) = editing(ui) else {
                    return;
                };
                let mesh = core.editable_mesh(id);
                if let (Some(s), Some(mesh)) = (ui.mesh.session.as_mut(), mesh) {
                    s.selection = convert_selection(&mesh, &s.selection, m);
                    s.mode = m;
                    s.hover = None;
                }
            }
            MeshCmd::SelectAll => {
                let Some(id) = editing(ui) else {
                    return;
                };
                let mesh = core.editable_mesh(id);
                if let (Some(s), Some(mesh)) = (ui.mesh.session.as_mut(), mesh) {
                    s.selection = select_all(&mesh, s.mode);
                }
            }
            MeshCmd::Boolean(op) => {
                let ids = core.selection.ids().to_vec();
                if let [target, cutter] = ids[..] {
                    exit(core, ui);
                    let names = (
                        core.active_world().name(target),
                        core.active_world().name(cutter),
                    );
                    let r = core.mesh_boolean(target, cutter, op, false);
                    if ui
                        .report(r, |_| format!("{} {} → {}", op.label(), names.1, names.0))
                        .is_some()
                    {
                        core.selection.set(Some(target));
                    }
                }
            }
            MeshCmd::Draw(shape) => super::draw_tool::toggle(core, ui, shape),
            _ => run_op(core, ui, self),
        }
    }
}

/// The mesh operation `cmd` stands for, on the session's selection.
pub fn op_for(cmd: MeshCmd, ui: &UiState) -> Option<MeshOp> {
    let s = ui.mesh.session.as_ref()?;
    let sel = &s.selection;
    Some(match cmd {
        MeshCmd::Extrude if !sel.faces.is_empty() => MeshOp::Extrude {
            faces: sel.faces.clone(),
            distance: ui.mesh.extrude,
        },
        MeshCmd::Extrude => MeshOp::ExtrudeEdges {
            edges: sel.edges.clone(),
            distance: ui.mesh.extrude,
        },
        MeshCmd::Inset => MeshOp::Inset {
            faces: sel.faces.clone(),
            amount: ui.mesh.inset,
        },
        MeshCmd::Bevel => MeshOp::Bevel {
            edges: sel.edges.clone(),
            width: ui.mesh.bevel,
        },
        MeshCmd::Subdivide if !sel.faces.is_empty() => MeshOp::Subdivide {
            faces: sel.faces.clone(),
        },
        MeshCmd::Subdivide => MeshOp::SubdivideEdges {
            edges: sel.edges.clone(),
        },
        MeshCmd::LoopCut => MeshOp::LoopCut {
            edge: *sel.edges.first()?,
            position: 0.5,
        },
        MeshCmd::Merge => MeshOp::Merge {
            vertices: sel.vertices.clone(),
        },
        MeshCmd::Weld => MeshOp::Weld {
            vertices: sel.vertices.clone(),
            distance: 0.01,
        },
        MeshCmd::DeleteFaces => MeshOp::DeleteFaces {
            faces: sel.faces.clone(),
        },
        MeshCmd::Flip => MeshOp::Flip {
            faces: sel.faces.clone(),
        },
        _ => return None,
    })
}

fn run_op(core: &mut EditorCore, ui: &mut UiState, cmd: MeshCmd) {
    let Some(id) = editing(ui) else {
        ui.status("Edit a mesh first (Ctrl+E)");
        return;
    };
    let Some(op) = op_for(cmd, ui) else {
        return;
    };
    let label = op.label();
    let Some(selection) = ui.report(core.apply_mesh_op(id, &op), |_| label.to_string()) else {
        return;
    };
    if let Some(s) = ui.mesh.session.as_mut() {
        if !selection.faces.is_empty() {
            s.mode = ElementMode::Face;
        } else if !selection.edges.is_empty() {
            s.mode = ElementMode::Edge;
        } else if !selection.vertices.is_empty() {
            s.mode = ElementMode::Vertex;
        }
        s.selection = selection;
        s.hover = None;
    }
}

// --------------------------------------------------------------- inspector

/// The "Mesh selection" card of the inspector while editing: element
/// counts, the material of the selected faces, their UV projection and
/// smoothing.
pub fn inspector_card(u: &mut egui::Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Some(s) = &ui.mesh.session else {
        return;
    };
    let id = s.id;
    let faces = s.selection.faces.clone();
    let Some(mesh) = core.editable_mesh(id) else {
        return;
    };
    let mut set_material: Option<Option<String>> = None;
    let mut new_uv = None;
    let mut new_smooth = None;
    egui::Frame::new()
        .fill(PALETTE.bg_raised)
        .corner_radius(6)
        .inner_margin(egui::Margin::same(8))
        .show(u, |u| {
            u.label(
                RichText::new(format!("{}  Mesh editing", icons::POLYGON))
                    .strong()
                    .color(PALETTE.text),
            );
            u.label(
                RichText::new(format!(
                    "{} vertices · {} faces · {}",
                    mesh.vertices.len(),
                    mesh.faces.len(),
                    selection_summary(&s.selection)
                ))
                .small()
                .color(PALETTE.text_dim),
            );
            if faces.is_empty() {
                super::widgets::hint(
                    u,
                    "Select faces (face mode, 3) to give them a material, move their texture or smooth them. Dropping a material onto a face works too.",
                );
                return;
            }
            let first = &mesh.faces[faces[0] as usize];
            // Material: the asset of the first face's slot.
            let mr = core
                .active_world()
                .get::<ember_runtime::core::MeshRenderer>(id)
                .map(|m| (*m).clone());
            let slot_path = |slot: u32| -> Option<String> {
                let mr = mr.as_ref()?;
                if slot == 0 {
                    mr.material_asset.clone()
                } else {
                    mr.material_slots.get(slot as usize).cloned().flatten()
                }
            };
            let mut path = slot_path(first.material);
            let same = faces
                .iter()
                .all(|f| mesh.faces[*f as usize].material == first.material);
            super::widgets::row(u, "Material", |u| {
                let files = &ui.assets.files;
                let mut ctx = super::reflect::FieldCtx {
                    files,
                    dragging_asset: &mut ui.dragging_asset,
                    dragging_entities: &mut ui.hierarchy.dragging,
                    entities: &[],
                };
                if super::reflect::asset_field(
                    u,
                    ("mesh_face_material", id.0),
                    &mut path,
                    &[ember_runtime::core::lookdev::MATERIAL_EXTENSION],
                    &mut ctx,
                ) {
                    set_material = Some(path.clone());
                }
            });
            if !same {
                super::widgets::hint(u, "The selected faces use different materials; picking one sets them all.");
            }
            let mut uv = first.uv;
            let mut changed = false;
            super::widgets::row(u, "UV offset", |u| {
                changed |= u
                    .add(egui::DragValue::new(&mut uv.offset.x).speed(0.01).prefix("u "))
                    .changed();
                changed |= u
                    .add(egui::DragValue::new(&mut uv.offset.y).speed(0.01).prefix("v "))
                    .changed();
            });
            super::widgets::row(u, "UV tiling", |u| {
                changed |= u
                    .add(
                        egui::DragValue::new(&mut uv.scale.x)
                            .speed(0.01)
                            .range(0.01..=1000.0)
                            .prefix("u "),
                    )
                    .changed();
                changed |= u
                    .add(
                        egui::DragValue::new(&mut uv.scale.y)
                            .speed(0.01)
                            .range(0.01..=1000.0)
                            .prefix("v "),
                    )
                    .changed();
            });
            super::widgets::row(u, "UV rotation", |u| {
                changed |= u
                    .add(
                        egui::DragValue::new(&mut uv.rotation)
                            .speed(1.0)
                            .range(-360.0..=360.0)
                            .suffix("°"),
                    )
                    .changed();
                if u
                    .small_button("Reset")
                    .on_hover_text("World-aligned 1 m texture grid again")
                    .clicked()
                {
                    uv = ember_runtime::core::FaceUv::default();
                    changed = true;
                }
            });
            if changed && uv.is_valid() {
                new_uv = Some(uv);
            }
            let mut smooth = first.smooth != 0;
            super::widgets::row(u, "Smooth", |u| {
                if super::widgets::checkbox(u, &mut smooth)
                    .on_hover_text("Smooth shading across these faces (curved surfaces); off: flat, hard edges")
                    .changed()
                {
                    new_smooth = Some(u32::from(smooth));
                }
            });
        });
    if let Some(path) = set_material {
        let r = core.set_face_material(id, &faces, path.as_deref());
        ui.report(r, |_| "Face material set".into());
    }
    if let Some(uv) = new_uv {
        // One undo step per drag of a field: merged while it continues.
        let op = MeshOp::SetUv {
            faces: faces.clone(),
            uv,
        };
        let r = core.apply_mesh_op(id, &op);
        ui.report(r, |_| String::new());
    }
    if let Some(group) = new_smooth {
        let op = MeshOp::SetSmooth { faces, group };
        let r = core.apply_mesh_op(id, &op);
        ui.report(r, |_| String::new());
    }
}

/// Puts the material `path` on the face of `id` under the world ray `ray`
/// (or on every selected face when that face is one of them): the
/// counterpart of dropping a material onto an object. Returns `false` when
/// `id` is not an editable mesh or the ray misses it.
pub fn drop_material(
    core: &mut EditorCore,
    ui: &mut UiState,
    id: EntityId,
    ray: (Vec3, Vec3),
    path: &str,
) -> bool {
    let Some(mesh) = core.editable_mesh(id) else {
        return false;
    };
    let Some((face, _)) = pick_face(&mesh, world_of(core, id), ray) else {
        return false;
    };
    let faces = match &ui.mesh.session {
        Some(s) if s.id == id && s.selection.faces.contains(&face) => s.selection.faces.clone(),
        _ => vec![face],
    };
    let n = faces.len();
    let r = core.set_face_material(id, &faces, Some(path));
    ui.report(r, |_| {
        format!(
            "{} on {} — Shift+drop for the whole object",
            path.rsplit('/').next().unwrap_or(path),
            if n == 1 {
                "the face".to_string()
            } else {
                format!("{n} faces")
            }
        )
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Mat4;

    fn camera() -> CameraDesc {
        // Looking down -Z from z = 5 at a unit cube centred on the origin.
        let eye = Vec3::new(0.0, 0.0, 5.0);
        CameraDesc {
            view: Mat4::from_translation(-eye),
            position: eye,
            fov_y_radians: 60f32.to_radians(),
            near: 0.1,
            far: 100.0,
            ortho_half_height: None,
            ..CameraDesc::default()
        }
    }

    fn cube() -> EditableMesh {
        EditableMesh::cuboid(Vec3::splat(-0.5), Vec3::splat(0.5))
    }

    fn view(cam: &CameraDesc) -> MeshView<'_> {
        MeshView {
            cam,
            size: Vec2::new(800.0, 600.0),
            world: Affine3A::IDENTITY,
        }
    }

    #[test]
    fn the_face_under_the_cursor_is_the_front_one() {
        let cam = camera();
        let v = view(&cam);
        let mesh = cube();
        let centre = v.project(Vec3::ZERO).unwrap();
        let Some(Element::Face(f)) = pick(&mesh, ElementMode::Face, &v, centre) else {
            panic!("no face");
        };
        // +Z faces the camera.
        assert!(mesh.face_normal(f as usize).z > 0.9);
        assert!(v.front_facing(&mesh, f as usize));
    }

    #[test]
    fn vertices_and_edges_pick_the_visible_one() {
        let cam = camera();
        let v = view(&cam);
        let mesh = cube();
        // The front top-right corner (0.5, 0.5, 0.5) hides nothing here,
        // but the back corner projects nearby: the front one wins.
        let front = v.project(Vec3::splat(0.5)).unwrap();
        let Some(Element::Vertex(i)) = pick(&mesh, ElementMode::Vertex, &v, front) else {
            panic!("no vertex");
        };
        assert_eq!(mesh.vertices[i as usize], Vec3::splat(0.5));
        // An edge picked at the middle of the front top edge.
        let mid = v.project(Vec3::new(0.0, 0.5, 0.5)).unwrap();
        let Some(Element::Edge(e)) = pick(&mesh, ElementMode::Edge, &v, mid) else {
            panic!("no edge");
        };
        let (a, b) = (mesh.vertices[e[0] as usize], mesh.vertices[e[1] as usize]);
        assert_eq!((a.y, a.z, b.y, b.z), (0.5, 0.5, 0.5, 0.5));
        // Far from everything: nothing.
        assert_eq!(
            pick(&mesh, ElementMode::Vertex, &v, Vec2::new(5.0, 5.0)),
            None
        );
    }

    #[test]
    fn a_box_selects_only_visible_elements() {
        let cam = camera();
        let v = view(&cam);
        let mesh = cube();
        let all = in_box(
            &mesh,
            ElementMode::Vertex,
            &v,
            Vec2::ZERO,
            Vec2::new(800.0, 600.0),
        );
        // The four front corners; the back ones are hidden by the cube.
        assert_eq!(all.len(), 4);
        let faces = in_box(
            &mesh,
            ElementMode::Face,
            &v,
            Vec2::ZERO,
            Vec2::new(800.0, 600.0),
        );
        assert_eq!(faces.len(), 1);
    }

    #[test]
    fn selections_convert_between_modes() {
        let mesh = cube();
        let top = (0..6).find(|f| mesh.face_normal(*f).y > 0.9).unwrap() as u32;
        let faces = MeshSelection::faces(vec![top]);
        let verts = convert_selection(&mesh, &faces, ElementMode::Vertex);
        assert_eq!(verts.vertices.len(), 4);
        let edges = convert_selection(&mesh, &faces, ElementMode::Edge);
        assert_eq!(edges.edges.len(), 4);
        // Back from the vertices: the face they cover, and its edges.
        assert_eq!(
            convert_selection(&mesh, &verts, ElementMode::Face).faces,
            vec![top]
        );
        assert_eq!(
            convert_selection(&mesh, &verts, ElementMode::Edge)
                .edges
                .len(),
            4
        );
        assert_eq!(select_all(&mesh, ElementMode::Edge).edges.len(), 12);
    }

    #[test]
    fn clicks_toggle_with_shift_and_replace_without() {
        let mut s = MeshSelection::default();
        select(&mut s, Element::Face(1), false);
        select(&mut s, Element::Face(2), true);
        assert_eq!(s.faces, vec![1, 2]);
        select(&mut s, Element::Face(1), true);
        assert_eq!(s.faces, vec![2]);
        select(&mut s, Element::Vertex(3), false);
        assert!(s.faces.is_empty());
        assert_eq!(s.vertices, vec![3]);
        assert!(is_selected(&s, Element::Vertex(3)));
    }

    #[test]
    fn gizmo_changes_move_vertices_in_mesh_space() {
        let mesh = cube();
        // The object stands at x = 10, turned 90° about Y and twice as big.
        let world = Affine3A::from_scale_rotation_translation(
            Vec3::splat(2.0),
            Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            Vec3::new(10.0, 0.0, 0.0),
        );
        // A world move of +1 on X.
        let delta = Affine3A::from_translation(Vec3::X);
        let v = [7u32];
        let p = moved_positions(&mesh, &v, world, delta);
        let before = world.transform_point3(mesh.vertices[7]);
        let after = world.transform_point3(p[0]);
        assert!((after - before - Vec3::X).length() < 1e-5);
    }
}
