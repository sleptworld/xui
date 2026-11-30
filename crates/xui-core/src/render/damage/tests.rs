use xui_interface::Bounds;
use xui_render_graph::SampleExpansion;

use super::policy::{
    DEFAULT_MAX_RECTS, DamageCostModel, DamageOptimizer, DamagePolicy, DamageSample,
};
use super::region::{DamageRegion, TILE_GRID_THRESHOLD, contains};
use crate::{Affine, Point};

mod effects {
    use std::sync::Arc;

    use super::contains;
    use crate::render::{
        BackdropIsolation, BatchContent, BatchItem, BatchPrimitive, CompositeStyle,
        LayerDescriptor, Primitive, RenderTree, Shape, ShapePrimitive,
    };
    use xui_interface::{
        Bounds, Color, ComputedBackdropFilter, ComputedBackdropStyle, ComputedColorStyle,
        ComputedEffect, FilterQuality, NodeId, Point,
    };

    const VIEWPORT: Bounds = Bounds::new(Point::new(0.0, 0.0), Point::new(100.0, 100.0));

    fn blurred(sigma: f32) -> LayerDescriptor {
        LayerDescriptor {
            effects: Arc::from([ComputedEffect::Blur {
                sigma_x: sigma,
                sigma_y: sigma,
                quality: FilterQuality::Medium,
            }]),
            ..LayerDescriptor::default()
        }
    }

    fn rect_primitive(x: f32, y: f32, w: f32, h: f32, color: Color) -> Primitive {
        Primitive::Shape(ShapePrimitive {
            bounds: Bounds::from_origin_size((x, y), (w, h)),
            shape: Shape::Rect,
            fill: Some(ComputedColorStyle::Solid(color)),
            stroke: None,
            shadow: None,
        })
    }

    /// A blurred layer holding a square at 30..50.
    fn session() -> (RenderTree, NodeId) {
        let mut tree = RenderTree::new();
        let layer = tree.insert_layer(blurred(2.0));
        let square = tree.insert_primitive(rect_primitive(30.0, 30.0, 20.0, 20.0, Color::BLACK));
        tree.append_child(tree.root(), layer);
        tree.set_child(layer, Some(square));
        tree.frame(VIEWPORT).unwrap();
        (tree, layer)
    }

    /// What is drawn in the layer is as it was; what the parent shows of it
    /// is not.
    #[test]
    fn new_effects_damage_a_layer_in_its_parent_and_not_inside_it() {
        let (mut tree, layer) = session();
        tree.frame(VIEWPORT).unwrap();
        let before_layer = tree.world().layer_of_node(layer).unwrap();
        let before_rb = before_layer.render_bounds;
        let before_eff = before_layer.effect_version;

        tree.update_layer_descriptor(layer, blurred(6.0));
        let after = tree.frame(VIEWPORT).unwrap();
        let after_layer = after.layer_of_node(layer).unwrap();
        let layer_id = after_layer.id;

        assert_ne!(after_layer.effect_version, before_eff);
        assert!(
            after.layer_damage(layer_id).is_empty(),
            "{:?}",
            after.layer_damage(layer_id)
        );
        // The parent repaints the layer where it reaches now: further than
        // before, by the larger blur.
        let reach = (after_layer.render_bounds & VIEWPORT).unwrap();
        assert!(reach.width() > before_rb.width());
        let damage = after.root_damage().bounds().expect("the parent is damaged");
        assert!(
            contains(damage, reach),
            "{damage:?} does not cover {reach:?}"
        );
    }

    /// Isolation is not in the layer's program, so nothing else says the
    /// layer changed: its effect version does.
    #[test]
    fn an_effect_outside_the_program_still_repaints_the_layer() {
        let (mut tree, layer) = session();
        tree.frame(VIEWPORT).unwrap();
        let reach = tree.world().layer_of_node(layer).unwrap().render_bounds;
        tree.update_layer_descriptor(
            layer,
            LayerDescriptor {
                backdrop_isolation: BackdropIsolation::Isolate,
                ..blurred(2.0)
            },
        );
        let after = tree.frame(VIEWPORT).unwrap();
        let damage = after.root_damage().bounds().expect("the parent is damaged");
        assert!(
            contains(damage, reach),
            "{damage:?} does not cover {reach:?}"
        );
    }

    #[test]
    fn unchanged_frame_short_circuits_with_empty_damage() {
        let (mut tree, _) = session();
        let frame = tree.frame(VIEWPORT).unwrap();
        assert!(frame.root_damage().bounds().is_none());
        let frame2 = tree.frame(VIEWPORT).unwrap();
        assert!(frame2.root_damage().bounds().is_none());
        assert_eq!(frame2.dirty_region_count(), 0);
    }

    #[test]
    fn head_insertion_does_not_damage_unchanged_tail() {
        let mut tree = RenderTree::new();
        for i in 0..50 {
            let y = 20.0 + i as f32;
            let node = tree.insert_primitive(rect_primitive(10.0, y, 5.0, 1.0, Color::BLACK));
            tree.append_child(tree.root(), node);
        }
        tree.frame(VIEWPORT).unwrap();

        // Insert a tiny badge at index 0, far from the tail at y=20..70.
        let badge = tree.insert_primitive(rect_primitive(0.0, 0.0, 4.0, 4.0, Color::WHITE));
        tree.insert_child(tree.root(), 0, badge);
        let after = tree.frame(VIEWPORT).unwrap();
        let damage = after
            .root_damage()
            .bounds()
            .expect("badge should damage root");
        assert_eq!(damage, Bounds::from_origin_size((0.0, 0.0), (4.0, 4.0)));
    }

    #[test]
    fn canvas_batch_item_update_damages_only_changed_marker() {
        let mut tree = RenderTree::new();
        let make_batch = |marker_x: f32| {
            let mut items = Vec::new();
            items.push(BatchItem::new(rect_primitive(
                80.0,
                80.0,
                15.0,
                15.0,
                Color::BLACK,
            )));
            items.push(BatchItem::new(rect_primitive(
                marker_x,
                10.0,
                4.0,
                4.0,
                Color::WHITE,
            )));
            Primitive::Batch(BatchPrimitive::new(
                Arc::new(BatchContent::new(items)),
                Point::zero(),
            ))
        };
        let canvas = tree.insert_primitive(make_batch(5.0));
        tree.append_child(tree.root(), canvas);
        tree.frame(VIEWPORT).unwrap();

        // Move only item 1 from x=5..9 to x=7..11; static item 0 at 80..95 stays untouched!
        tree.update_primitive(canvas, make_batch(7.0));
        let after = tree.frame(VIEWPORT).unwrap();
        assert_eq!(
            after.root_damage().bounds(),
            Some(Bounds::from_origin_size((5.0, 10.0), (6.0, 4.0)))
        );
    }

    #[test]
    fn stacked_non_backdrop_layers_do_not_multiply_rects() {
        let mut tree = RenderTree::new();
        let mut first_prim = None;
        for i in 0..24 {
            let layer = tree.insert_layer(LayerDescriptor {
                composite: CompositeStyle {
                    opacity: 0.9,
                    ..CompositeStyle::default()
                },
                ..LayerDescriptor::default()
            });
            let prim =
                tree.insert_primitive(rect_primitive(i as f32, i as f32, 20.0, 20.0, Color::BLACK));
            if first_prim.is_none() {
                first_prim = Some(prim);
            }
            tree.set_child(layer, Some(prim));
            tree.append_child(tree.root(), layer);
        }
        tree.frame(VIEWPORT).unwrap();

        // Mutate only the very first primitive; none of the 23 subsequent
        // opacity layers read their backdrop.
        tree.update_primitive(
            first_prim.unwrap(),
            rect_primitive(0.0, 0.0, 20.0, 20.0, Color::WHITE),
        );
        let after = tree.frame(VIEWPORT).unwrap();
        let root = after.root_damage();
        assert_eq!(root.rects().len(), 1);
        assert_eq!(
            root.bounds(),
            Some(Bounds::from_origin_size((0.0, 0.0), (20.0, 20.0)))
        );
    }

    #[test]
    fn nested_backdrop_inside_blurred_layer_expands_prefix_damage() {
        let mut tree = RenderTree::new();
        let bg = tree.insert_primitive(rect_primitive(10.0, 10.0, 10.0, 10.0, Color::BLACK));
        let outer = tree.insert_layer(blurred(2.0));
        let inner = tree.insert_layer(LayerDescriptor {
            backdrop_style: Some(ComputedBackdropStyle {
                filters: Arc::from([ComputedBackdropFilter::Blur {
                    sigma_x: 2.0,
                    sigma_y: 2.0,
                    quality: FilterQuality::Medium,
                }]),
                ..ComputedBackdropStyle::default()
            }),
            ..LayerDescriptor::default()
        });
        let inner_box = tree.insert_primitive(rect_primitive(18.0, 10.0, 20.0, 20.0, Color::WHITE));
        tree.set_child(inner, Some(inner_box));
        tree.set_child(outer, Some(inner));
        tree.append_child(tree.root(), bg);
        tree.append_child(tree.root(), outer);

        tree.frame(VIEWPORT).unwrap();

        // Mutate bg on the left; inner reads backdrop from root through outer.
        tree.update_primitive(bg, rect_primitive(10.0, 10.0, 10.0, 10.0, Color::WHITE));
        let after = tree.frame(VIEWPORT).unwrap();
        let damage = after.root_damage().bounds().expect("root damaged");
        // Must cover bg (10..20) AND reach past inner's left edge (18) due to
        // backdrop blur + outer blur expansion.
        assert!(
            damage.max.x > 20.0,
            "expected backdrop expansion, got {damage:?}"
        );
    }
}

#[test]
fn transformed_damage_is_clipped() {
    let mut output = DamageRegion::default();
    output.add_transformed(
        &DamageRegion::full(Bounds::from_origin_size((0.0, 0.0), (5.0, 5.0))),
        Affine::translate(8.0, 0.0),
        Bounds::from_origin_size((0.0, 0.0), (10.0, 10.0)),
    );
    assert_eq!(
        output.bounds(),
        Some(Bounds::from_origin_size((8.0, 0.0), (2.0, 5.0)))
    );
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds {
    Bounds::from_origin_size((x, y), (w, h))
}

/// Exact geometric coverage check: subtracting every rect in `region` from
/// `probe` must leave zero uncovered area. Works for both overlapping and
/// disjoint tile-grid decompositions.
fn covers(region: &DamageRegion, probe: Bounds) -> bool {
    let mut remaining = vec![probe];
    for &cover in region.rects() {
        let mut next = Vec::with_capacity(remaining.len());
        for piece in remaining {
            let Some(cut) = piece & cover else {
                next.push(piece);
                continue;
            };
            if cut.min.y > piece.min.y {
                next.push(Bounds::new(piece.min, Point::new(piece.max.x, cut.min.y)));
            }
            if cut.max.y < piece.max.y {
                next.push(Bounds::new(Point::new(piece.min.x, cut.max.y), piece.max));
            }
            if cut.min.x > piece.min.x {
                next.push(Bounds::new(
                    Point::new(piece.min.x, cut.min.y),
                    Point::new(cut.min.x, cut.max.y),
                ));
            }
            if cut.max.x < piece.max.x {
                next.push(Bounds::new(
                    Point::new(cut.max.x, cut.min.y),
                    Point::new(piece.max.x, cut.max.y),
                ));
            }
        }
        remaining = next;
        if remaining.is_empty() {
            return true;
        }
    }
    remaining.is_empty()
}

#[test]
fn simplify_folds_a_contained_rect_away() {
    let mut region = DamageRegion::default();
    region.add(rect(0.0, 0.0, 100.0, 100.0));
    region.add(rect(10.0, 10.0, 5.0, 5.0));
    region.simplify();
    assert_eq!(region.rects(), &[rect(0.0, 0.0, 100.0, 100.0)]);
}

#[test]
fn simplify_merges_overlapping_rects_it_barely_grows() {
    let mut region = DamageRegion::default();
    region.add(rect(0.0, 0.0, 100.0, 10.0));
    region.add(rect(90.0, 0.0, 100.0, 10.0));
    region.simplify();
    assert_eq!(region.rects(), &[rect(0.0, 0.0, 190.0, 10.0)]);
}

#[test]
fn simplify_keeps_rects_whose_union_would_waste_space() {
    let mut region = DamageRegion::default();
    region.add(rect(0.0, 0.0, 10.0, 10.0));
    region.add(rect(500.0, 500.0, 10.0, 10.0));
    region.simplify();
    assert_eq!(region.rects().len(), 2);
}

/// Simplification may only ever grow the covered area. Losing a pixel here
/// means a stale pixel left on screen.
#[test]
fn simplify_never_drops_coverage() {
    for count in [2, 17, TILE_GRID_THRESHOLD, TILE_GRID_THRESHOLD + 1, 200] {
        let mut region = DamageRegion::default();
        let probes: Vec<Bounds> = (0..count)
            .map(|i| {
                let i = i as f32;
                rect((i * 7.0) % 400.0, (i * 13.0) % 300.0, 12.0, 9.0)
            })
            .collect();
        for probe in &probes {
            region.add(*probe);
        }
        region.simplify();
        assert!(region.rects().len() <= DEFAULT_MAX_RECTS, "count {count}");
        for probe in &probes {
            assert!(
                covers(&region, *probe),
                "simplify dropped coverage of {probe:?} at count {count}"
            );
        }
    }
}

/// Left and right sidebars with interleaved Y coordinates must stay
/// spatially separated instead of collapsing into full-width strips.
#[test]
fn tile_grid_separates_left_and_right_clusters() {
    let mut region = DamageRegion::default();
    let mut probes = Vec::new();
    for i in 0..40 {
        let y = i as f32 * 20.0;
        let left = rect(10.0, y, 40.0, 12.0);
        let right = rect(1850.0, y + 5.0, 40.0, 12.0);
        probes.push(left);
        probes.push(right);
        region.add(left);
        region.add(right);
    }
    region.simplify_with(
        DamagePolicy::gpu_default(),
        Some(rect(0.0, 0.0, 1920.0, 1080.0)),
    );
    assert!(region.rects().len() <= DEFAULT_MAX_RECTS);
    for probe in &probes {
        assert!(covers(&region, *probe), "missing {probe:?}");
    }
    // The middle empty band (x = 300..1600) must remain completely untouched.
    let center = rect(300.0, 0.0, 1300.0, 1080.0);
    assert!(
        !region.intersects(center),
        "tile grid merged across empty center: {:?}",
        region.rects()
    );
}

/// A region far past the tile threshold still has to come out bounded in
/// linear time without losing coverage.
#[test]
fn simplify_bounds_a_huge_region_without_losing_coverage() {
    let mut region = DamageRegion::default();
    let probes: Vec<Bounds> = (0..20_000)
        .map(|i| {
            let i = i as f32;
            rect((i * 3.0) % 1900.0, (i * 11.0) % 1000.0, 4.0, 4.0)
        })
        .collect();
    for probe in &probes {
        region.add(*probe);
    }
    let started = std::time::Instant::now();
    region.simplify();
    let elapsed = started.elapsed();
    assert!(region.rects().len() <= DEFAULT_MAX_RECTS);
    for probe in &probes {
        assert!(covers(&region, *probe), "tile merge dropped {probe:?}");
    }
    assert!(
        elapsed < std::time::Duration::from_millis(50),
        "simplify took {elapsed:?} on 20k rects"
    );
}

#[test]
fn backdrop_expands_only_intersecting_damage() {
    let damage = DamageRegion::full(Bounds::from_origin_size((0.0, 0.0), (2.0, 2.0)));
    let affected = damage.backdrop_damage(
        Bounds::from_origin_size((3.0, 0.0), (4.0, 4.0)),
        SampleExpansion {
            left: 2.0,
            top: 0.0,
            right: 2.0,
            bottom: 0.0,
        },
    );
    assert_eq!(
        affected.bounds(),
        Some(Bounds::from_origin_size((3.0, 0.0), (1.0, 2.0)))
    );
}

const SEED: DamageCostModel = DamageCostModel {
    frame_us: 20.0,
    rect_us: 10.0,
    kilopixel_us: 5.0,
};

fn optimizer() -> DamageOptimizer {
    DamageOptimizer::new(DamagePolicy::gpu_default(), SEED)
}

/// Frames of one to twelve rects and up to 1.5M pixels, costing `cost`.
fn teach(optimizer: &mut DamageOptimizer, frames: usize, cost: impl Fn(f64, f64) -> f64) {
    for i in 0..frames {
        let rects = 1 + i % 12;
        let kilopixels = 10.0 + ((i * 337) % 1500) as f64;
        optimizer.observe(DamageSample {
            rects,
            pixels: kilopixels * 1000.0,
            cost_us: cost((rects - 1) as f64, kilopixels),
        });
    }
}

fn merge_cost(optimizer: &DamageOptimizer) -> f32 {
    optimizer.policy().merge_cost_pixels
}

#[test]
fn optimizer_starts_at_its_seed() {
    assert_eq!(merge_cost(&optimizer()), 2000.0);
}

#[test]
fn optimizer_converges_on_the_marginal_cost_of_a_rect() {
    let mut optimizer = optimizer();
    // The 100 us a frame costs whatever it draws is not a rect's.
    teach(&mut optimizer, 400, |rects, kpx| {
        100.0 + 10.0 * rects + 2.5 * kpx
    });
    let learned = merge_cost(&optimizer);
    assert!((learned - 4000.0).abs() < 300.0, "{learned}");
}

#[test]
fn optimizer_holds_still_on_one_unvarying_repaint() {
    // A spinner: forgetting without a prior winds up on this, to infinity.
    let mut optimizer = optimizer();
    for _ in 0..200_000 {
        optimizer.observe(DamageSample {
            rects: 1,
            pixels: 400.0,
            cost_us: 22.0,
        });
    }
    let learned = merge_cost(&optimizer);
    assert!((learned - 2000.0).abs() < 50.0, "{learned}");
}

#[test]
fn optimizer_follows_a_workload_that_really_changed() {
    let mut optimizer = optimizer();
    teach(&mut optimizer, 300, |rects, kpx| {
        20.0 + 10.0 * rects + 5.0 * kpx
    });
    teach(&mut optimizer, 600, |rects, kpx| {
        20.0 + 100.0 * rects + 12.5 * kpx
    });
    let learned = merge_cost(&optimizer);
    assert!((learned - 8000.0).abs() < 800.0, "{learned}");
}

#[test]
fn optimizer_shrugs_off_spikes_and_bad_samples() {
    let mut optimizer = optimizer();
    teach(&mut optimizer, 300, |rects, kpx| {
        20.0 + 10.0 * rects + 5.0 * kpx
    });
    let before = merge_cost(&optimizer);
    for (rects, pixels, cost_us) in [
        (2, 50_000.0, 1e9),
        (0, 1.0, 1.0),
        (1, f64::NAN, 1.0),
        (1, 1.0, f64::INFINITY),
        (1, 1.0, -1.0),
    ] {
        optimizer.observe(DamageSample {
            rects,
            pixels,
            cost_us,
        });
    }
    let after = merge_cost(&optimizer);
    assert!((after / before - 1.0).abs() < 0.05, "{before} -> {after}");
}

#[test]
fn optimizer_stays_near_its_seed_however_wrong_the_samples() {
    for cost in [
        (|_, kpx| 1e6 - 100.0 * kpx) as fn(f64, f64) -> f64,
        |rects, _| 1e5 - 1e3 * rects,
        |rects, _| 1e6 * (rects + 1.0),
    ] {
        let mut optimizer = optimizer();
        teach(&mut optimizer, 2000, cost);
        let learned = merge_cost(&optimizer);
        assert!((249.0..=16_001.0).contains(&learned), "{learned}");
    }
}

#[test]
fn a_policy_in_physical_pixels_becomes_one_in_logical() {
    let logical = DamagePolicy::gpu_default().to_logical(2.0);
    assert_eq!(logical.merge_cost_pixels, 512.0);
}
