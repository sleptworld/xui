use xui_core::prelude::*;
use xui_core::widgets::WidgetType;
use xui_macros::component;

#[component]
fn drawing(controller: &CanvasController) {
    xui! { <canvas controller={controller.clone()} width={320.0} height={180.0} /> }
}

#[test]
fn a_component_mounts_canvas_as_a_host_widget() {
    let mut app = App::new(|app| {
        app.mount::<Drawing>(DrawingProps {
            controller: CanvasController::new(),
        });
    });
    let root = app.ui_runtime().root();
    let host = app.ui_runtime().children(root).next().unwrap();
    assert_eq!(
        app.ui_runtime().node(host).unwrap().node_type,
        WidgetType::Canvas
    );
    let _ = &mut app;
}

#[component]
fn layered_drawing(base: &CanvasController, marker_x: &f32) {
    xui! {
        <canvas
            layers={[
                base.layer(),
                {
                    let x = *marker_x;
                    CanvasLayer::painter(move |p| {
                        p.circle(xui_interface::Point::new(x, 20.0), 4.0, p.color());
                    })
                },
            ]}
            width={320.0}
            height={180.0}
        />
    }
}

#[test]
fn a_component_mounts_layered_canvas_with_controlled_and_inline_layers() {
    let mut app = App::new(|app| {
        let base = CanvasController::with_painter(|p| {
            p.rect(p.bounds(), p.color());
        });
        app.mount::<LayeredDrawing>(LayeredDrawingProps {
            base,
            marker_x: 42.0,
        });
    });
    let root = app.ui_runtime().root();
    let host = app.ui_runtime().children(root).next().unwrap();
    assert_eq!(
        app.ui_runtime().node(host).unwrap().node_type,
        WidgetType::Canvas
    );
    let _ = &mut app;
}
