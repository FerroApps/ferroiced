//! Scrolled layers: moving pixels instead of repainting them.
//!
//! A scrolled layer (see `Renderer::start_scroll_layer`) keeps its content
//! in the coordinates of the scrolled content and its offset apart, so
//! nothing it holds changes while it scrolls. Between two frames,
//! [`plan`] then finds the scrolled layers that only moved: their pixels
//! are moved in the buffer ([`Blit`], [`apply`]) and only the strip the
//! move uncovers, plus whatever really changed, is repainted.
//!
//! A layer falls back to a full repaint of its area when moving its pixels
//! would not give the pixels a repaint gives:
//!
//! - what is under it is not one opaque colour (a gradient or an image
//!   would move with it);
//! - it moved by its whole height or width, or more;
//! - an enclosing scrolled layer moved too, or its own position changed;
//! - something it contains is drawn outside it;
//! - it overlaps a layer moved before it.
//!
//! The compositor repaints everything when there is no previous frame and
//! when the size, the scale factor or the background colour change.
use crate::Layer;
use crate::core::{Rectangle, Size, Transformation, Vector};
use crate::engine;
use crate::graphics::damage::{self, Pair};

/// Where a layer is drawn: two whole-pixel translations, applied after
/// scaling to physical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Offset {
    /// Moves the layer's bounds: the offset of the scrolled layer it is
    /// drawn in (all of them, if nested).
    pub bounds: Vector,
    /// Moves the layer's content: `bounds` plus the layer's own offset,
    /// if it is a scrolled layer.
    pub content: Vector,
}

impl Offset {
    /// The layer's bounds in physical pixels.
    pub fn bounds(&self, layer: &Layer, scale_factor: f32) -> Rectangle {
        if self.bounds == Vector::ZERO {
            layer.bounds * scale_factor
        } else {
            layer.bounds * scale_factor - self.bounds
        }
    }

    /// The transformation from the layer's content to physical pixels.
    pub fn content(&self, scale_factor: f32) -> Transformation {
        Transformation::translate(-self.content.x, -self.content.y)
            * Transformation::scale(scale_factor)
    }
}

/// A scrolled layer's own offset in physical pixels, rounded to whole
/// pixels so that moving its pixels gives exactly what drawing it there
/// would.
fn own(layer: &Layer, scale_factor: f32) -> Vector {
    layer.scroll.map_or(Vector::ZERO, |offset| {
        Vector::new(
            (offset.x * scale_factor).round(),
            (offset.y * scale_factor).round(),
        )
    })
}

/// The [`Offset`] of every layer of a frame. Each scrolled layer's own
/// offset is rounded on its own, so a nested one moves exactly with the
/// layers around it.
pub fn offsets(layers: &[Layer], scale_factor: f32) -> Vec<Offset> {
    let mut offsets: Vec<Offset> = Vec::with_capacity(layers.len());

    for layer in layers {
        let bounds = layer
            .scroll_parent
            .and_then(|parent| offsets.get(parent))
            .map_or(Vector::ZERO, |parent| parent.content);

        offsets.push(Offset {
            bounds,
            content: bounds + own(layer, scale_factor),
        });
    }

    offsets
}

/// Pixels of a scrolled layer moved in the buffer before repainting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blit {
    /// The layer's pixels, `[x0, y0, x1, y1]`.
    pub rect: [i32; 4],
    /// The pixel at `(x, y)` moves to `(x - dx, y - dy)`: how far the
    /// content scrolled.
    pub delta: (i32, i32),
}

/// What to do with the buffer that holds `previous` to show `current`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// Pixels to move first.
    pub blits: Vec<Blit>,
    /// Logical regions to repaint afterwards.
    pub damage: Vec<Rectangle>,
}

/// Plans the next frame: the layers to move and what to repaint.
///
/// `size` is the buffer's size in physical pixels.
pub fn plan(
    previous: &[Layer],
    current: &[Layer],
    scale_factor: f32,
    size: Size<u32>,
) -> Plan {
    let before = offsets(previous, scale_factor);
    let after = offsets(current, scale_factor);

    let pairs = damage::align(previous, current, |a, b| {
        a.bounds == b.bounds
            && a.scroll.is_some() == b.scroll.is_some()
            && a.scroll_parent.is_some() == b.scroll_parent.is_some()
    });

    let mut matches = vec![None; current.len()];
    for pair in &pairs {
        if let Pair::Same(i, j) = *pair {
            matches[j] = Some(i);
        }
    }

    // A layer's bounds and what it draws, in logical screen coordinates.
    let bounds_of = |layer: &Layer, offset: &Offset| {
        offset.bounds(layer, scale_factor) * (1.0 / scale_factor)
    };
    let extent_px = |layer: &Layer, offset: &Offset| {
        layer.extent().and_then(|extent| {
            (extent * offset.content(scale_factor))
                .intersection(&offset.bounds(layer, scale_factor))
        })
    };
    let extent_of = |layer: &Layer, offset: &Offset| {
        extent_px(layer, offset).map(|extent| extent * (1.0 / scale_factor))
    };
    // Each primitive's area, on screen (logical): finer than the extent
    // for a layer that draws a few things far apart (a scroller and a
    // floating bar).
    let items_of = |layer: &Layer, offset: &Offset| -> Vec<Rectangle> {
        let bounds = offset.bounds(layer, scale_factor);
        let transformation = offset.content(scale_factor);

        layer
            .item_bounds()
            .filter_map(|item| (item * transformation).intersection(&bounds))
            .map(|item| item * (1.0 / scale_factor))
            .collect()
    };

    let surface = Rectangle::new(
        crate::core::Point::ORIGIN,
        Size::new(size.width as f32, size.height as f32),
    );

    // The scrolled layers to move, in drawing order.
    let mut blits: Vec<(usize, usize, Blit)> = Vec::new();

    for (j, layer) in current.iter().enumerate() {
        if layer.scroll.is_none() {
            continue;
        }

        let Some(i) = matches[j] else {
            continue;
        };

        let delta = after[j].content - before[i].content;

        if delta == Vector::ZERO || after[j].bounds != before[i].bounds {
            continue;
        }

        // Every enclosing scrolled layer stayed where it was.
        let still = ancestors(current, j).all(|a| {
            matches[a].is_some_and(|b| {
                own(&current[a], scale_factor)
                    == own(&previous[b], scale_factor)
            })
        });

        if !still {
            continue;
        }

        let bounds = after[j].bounds(layer, scale_factor);
        let Some(visible) = bounds.intersection(&surface) else {
            continue;
        };
        let rect = engine::pixel_rect(visible, size.width, size.height);
        let [x0, y0, x1, y1] = rect;
        let (dx, dy) = (delta.x as i32, delta.y as i32);

        if dx.abs() >= x1 - x0 || dy.abs() >= y1 - y0 {
            continue;
        }

        let pixels = Rectangle::new(
            crate::core::Point::new(x0 as f32, y0 as f32),
            Size::new((x1 - x0) as f32, (y1 - y0) as f32),
        );

        // What is drawn inside it stays inside it (or it would not move).
        // A layer paints only inside the pixels of its bounds (its clip
        // mask) and of what it draws.
        let inside = |region: Rectangle| {
            let [a, b, c, d] =
                engine::pixel_rect(region, size.width, size.height);

            a >= c || b >= d || (a >= x0 && b >= y0 && c <= x1 && d <= y1)
        };
        let contained = |layers: &[Layer], offsets: &[Offset], root| {
            descendants(layers, root).all(|k| {
                inside(offsets[k].bounds(&layers[k], scale_factor))
                    || extent_px(&layers[k], &offsets[k]).is_none_or(|extent| {
                        extent.x.floor() >= x0 as f32
                            && extent.y.floor() >= y0 as f32
                            && (extent.x + extent.width).ceil() <= x1 as f32
                            && (extent.y + extent.height).ceil() <= y1 as f32
                    })
            })
        };

        if !contained(current, &after, j) || !contained(previous, &before, i) {
            continue;
        }

        if !uniform_under(current, &after, j, pixels, scale_factor)
            || !uniform_under(previous, &before, i, pixels, scale_factor)
        {
            continue;
        }

        if blits.iter().any(|(_, _, blit)| overlap(blit.rect, rect)) {
            continue;
        }

        blits.push((
            i,
            j,
            Blit {
                rect,
                delta: (dx, dy),
            },
        ));
    }

    let to_logical = |[x0, y0, x1, y1]: [i32; 4]| {
        Rectangle::new(
            crate::core::Point::new(x0 as f32, y0 as f32),
            Size::new((x1 - x0) as f32, (y1 - y0) as f32),
        ) * (1.0 / scale_factor)
    };

    // A region of the previous frame, where its pixels are after the blits.
    let moved = |region: Rectangle| -> Vec<Rectangle> {
        let mut regions = vec![region];

        for (_, _, blit) in &blits {
            let area = to_logical(blit.rect);

            if let Some(inside) = region.intersection(&area) {
                let shift = Vector::new(
                    blit.delta.0 as f32 / scale_factor,
                    blit.delta.1 as f32 / scale_factor,
                );

                regions.extend((inside - shift).intersection(&area));
            }
        }

        regions
    };

    // The blit (and its delta) each layer moves with.
    let moved_with = |layers: &[Layer], index: usize, own_too: bool| {
        let mut chain = own_too
            .then_some(index)
            .into_iter()
            .chain(ancestors(layers, index));

        chain
            .find_map(|k| {
                blits
                    .iter()
                    .find(|(_, j, _)| *j == k)
                    .map(|(_, _, blit)| blit.delta)
            })
            .map_or(Vector::ZERO, |(dx, dy)| Vector::new(dx as f32, dy as f32))
    };

    let mut damage = Vec::new();

    for pair in pairs {
        match pair {
            Pair::Same(i, j) => {
                let (old, new) = (&previous[i], &current[j]);
                let shift_bounds = after[j].bounds - before[i].bounds;
                let shift_content = after[j].content - before[i].content;

                if shift_bounds == moved_with(current, j, false)
                    && shift_content == moved_with(current, j, true)
                {
                    let bounds = bounds_of(new, &after[j]);
                    let content = Vector::new(
                        after[j].content.x / scale_factor,
                        after[j].content.y / scale_factor,
                    );

                    damage.extend(
                        Layer::damage(old, new).into_iter().filter_map(
                            |region| (region - content).intersection(&bounds),
                        ),
                    );
                } else {
                    damage.extend(moved(bounds_of(old, &before[i])));
                    damage.push(bounds_of(new, &after[j]));
                }
            }
            Pair::Changed(i, j) => {
                damage.extend(
                    extent_of(&previous[i], &before[i])
                        .into_iter()
                        .flat_map(&moved),
                );
                damage.extend(extent_of(&current[j], &after[j]));
            }
            Pair::Removed(i) => {
                damage.extend(
                    extent_of(&previous[i], &before[i])
                        .into_iter()
                        .flat_map(&moved),
                );
            }
            Pair::Added(j) => {
                damage.extend(extent_of(&current[j], &after[j]));
            }
        }
    }

    for (i, j, blit) in &blits {
        let area = to_logical(blit.rect);

        // The strip the move uncovers.
        let [x0, y0, x1, y1] = blit.rect;
        let (dx, dy) = blit.delta;

        // At least one logical pixel thick (and grown into the layer):
        // `damage::group` drops thinner regions, and one physical pixel is
        // less than that above a scale factor of 1.
        let thick = scale_factor.ceil() as i32;
        let (dx, dy) = (
            dx.signum() * dx.abs().max(thick),
            dy.signum() * dy.abs().max(thick),
        );

        if dy > 0 {
            damage.push(to_logical([x0, (y1 - dy).max(y0), x1, y1]));
        } else if dy < 0 {
            damage.push(to_logical([x0, y0, x1, (y0 - dy).min(y1)]));
        }

        if dx > 0 {
            damage.push(to_logical([(x1 - dx).max(x0), y0, x1, y1]));
        } else if dx < 0 {
            damage.push(to_logical([x0, y0, (x0 - dx).min(x1), y1]));
        }

        let (dx, dy) = blit.delta;

        // What crosses an edge of the buffer across the move is cut there
        // before it is rasterized, which changes its anti-aliasing: such a
        // primitive is not the same once moved. Repaint it where it was
        // moved to and where it is. (A cut along the move, such as the
        // right edge in a vertical scroll, moves with it.)
        let cut = |item: &Rectangle| {
            (dy != 0
                && (item.y < surface.y
                    || item.y + item.height > surface.y + surface.height))
                || (dx != 0
                    && (item.x < surface.x
                        || item.x + item.width > surface.x + surface.width))
        };
        let crossing = |layers: &[Layer], offsets: &[Offset], root: usize| {
            std::iter::once(root)
                .chain(descendants(layers, root))
                .flat_map(|k| {
                    let transformation = offsets[k].content(scale_factor);

                    layers[k]
                        .item_bounds()
                        .map(move |item| (item * transformation).expand(1.0))
                        .filter(|item| cut(item))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        let delta_px = Vector::new(dx as f32, dy as f32);

        damage.extend(crossing(previous, &before, *i).into_iter().filter_map(
            |item| {
                ((item - delta_px) * (1.0 / scale_factor)).intersection(&area)
            },
        ));
        damage.extend(crossing(current, &after, *j).into_iter().filter_map(
            |item| (item * (1.0 / scale_factor)).intersection(&area),
        ));

        // Layers drawn over it moved with it: repaint where they were
        // moved to and where they are.
        let shift =
            Vector::new(dx as f32 / scale_factor, dy as f32 / scale_factor);

        for k in (i + 1..previous.len())
            .filter(|k| !ancestors(previous, *k).any(|a| a == *i))
        {
            damage.extend(
                items_of(&previous[k], &before[k])
                    .into_iter()
                    .filter_map(|item| (item - shift).intersection(&area)),
            );
        }

        for k in (j + 1..current.len())
            .filter(|k| !ancestors(current, *k).any(|a| a == *j))
        {
            damage.extend(
                items_of(&current[k], &after[k])
                    .into_iter()
                    .filter_map(|item| item.intersection(&area)),
            );
        }
    }

    Plan {
        blits: blits.into_iter().map(|(_, _, blit)| blit).collect(),
        damage,
    }
}

/// The scrolled layers `index` is drawn in, innermost first.
fn ancestors(layers: &[Layer], index: usize) -> impl Iterator<Item = usize> {
    std::iter::successors(layers[index].scroll_parent, |parent| {
        layers.get(*parent).and_then(|layer| layer.scroll_parent)
    })
}

/// The layers drawn inside the scrolled layer `root` (they follow it).
fn descendants(layers: &[Layer], root: usize) -> impl Iterator<Item = usize> {
    (root + 1..layers.len())
        .filter(move |k| ancestors(layers, *k).any(|a| a == root))
}

fn overlap(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Whether everything drawn before layer `index` inside `pixels` (physical)
/// is one opaque quad: then the layer's pixels can move over it.
fn uniform_under(
    layers: &[Layer],
    offsets: &[Offset],
    index: usize,
    pixels: Rectangle,
    scale_factor: f32,
) -> bool {
    let target = [
        pixels.x as i32,
        pixels.y as i32,
        (pixels.x + pixels.width) as i32,
        (pixels.y + pixels.height) as i32,
    ];
    let mut uniform = false;

    for (layer, offset) in layers[..index].iter().zip(offsets) {
        let bounds = offset.bounds(layer, scale_factor);

        if !bounds.intersects(&pixels) {
            continue;
        }

        let transformation = offset.content(scale_factor);
        // Whether `region` (content coordinates) paints any of the pixels,
        // counting every pixel it touches.
        let clipped = |region: Rectangle| {
            (region * transformation).intersection(&bounds).is_some_and(
                |region| {
                    region.x.floor() < pixels.x + pixels.width
                        && (region.x + region.width).ceil() > pixels.x
                        && region.y.floor() < pixels.y + pixels.height
                        && (region.y + region.height).ceil() > pixels.y
                },
            )
        };

        let _ = layer.parts(|quad| {
            if !clipped(crate::layer::quad_paint_bounds(&quad.0)) {
                return;
            }

            uniform = pixels.is_within(&bounds)
                && engine::opaque_interior(&quad.0, &quad.1, transformation)
                    .is_some_and(|[x0, y0, x1, y1]| {
                        x0 <= target[0]
                            && y0 <= target[1]
                            && x1 >= target[2]
                            && y1 >= target[3]
                    });
        });

        if layer.other_bounds().any(clipped) {
            uniform = false;
        }
    }

    uniform
}

/// Moves the pixels of `blit` in `buffer` (`width` pixels per row).
pub fn apply(buffer: &mut [u32], width: usize, blit: &Blit) {
    let [x0, y0, x1, y1] = blit.rect;
    let (dx, dy) = blit.delta;

    // Destination rows and columns whose source is inside the rect too.
    let (top, bottom) = (y0.max(y0 - dy), y1.min(y1 - dy));
    let (left, right) = (x0.max(x0 - dx), x1.min(x1 - dx));

    if top >= bottom || left >= right {
        return;
    }

    let length = (right - left) as usize;
    let mut copy = |y: i32| {
        let source = (y + dy) as usize * width + (left + dx) as usize;
        let destination = y as usize * width + left as usize;

        buffer.copy_within(source..source + length, destination);
    };

    // Rows move up when `dy > 0`: copy them top to bottom, so no source row
    // is overwritten before it is read.
    if dy > 0 {
        (top..bottom).for_each(&mut copy);
    } else {
        (top..bottom).rev().for_each(&mut copy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Renderer;
    #[cfg(feature = "image")]
    use crate::core::image::Renderer as _;
    use crate::core::renderer::{Quad, Renderer as _};
    #[cfg(feature = "svg")]
    use crate::core::svg::Renderer as _;
    use crate::core::text::{self, Renderer as _};
    use crate::core::{
        Background, Border, Color, Font, Pixels, Point, Shadow, gradient,
    };
    use crate::graphics::Viewport;
    use crate::window::compositor::{Redrawn, redraw};

    const BACKGROUND: Color = Color::from_rgb(0.05, 0.05, 0.06);
    const SIZE: Size<u32> = Size::new(220, 180);
    const ROWS: usize = 40;
    const ROW: f32 = 23.0;

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Under {
        /// The list sits on one opaque colour (the case that moves pixels).
        Opaque,
        /// The list sits on a gradient: its pixels cannot move.
        Gradient,
    }

    #[derive(Debug, Clone, Copy)]
    struct Scene {
        /// Vertical scroll offset of the list (logical).
        offset: f32,
        /// Horizontal scroll offset of the code blocks inside it.
        nested: f32,
        under: Under,
        /// Height of the list (logical).
        height: f32,
    }

    impl Scene {
        fn at(offset: f32) -> Self {
            Self {
                offset,
                nested: 6.0,
                under: Under::Opaque,
                height: 112.0,
            }
        }
    }

    fn list(scene: &Scene) -> Rectangle {
        // Whole pixels at every tested scale, like a laid out panel.
        Rectangle::new(Point::new(16.0, 20.0), Size::new(152.0, scene.height))
    }

    /// The text of every row, shaped once (a widget keeps its paragraph in
    /// its state, so the same one is drawn frame after frame).
    fn paragraphs() -> Vec<crate::graphics::text::Paragraph> {
        use crate::core::text::Paragraph as _;

        (0..ROWS)
            .map(|i| {
                crate::graphics::text::Paragraph::with_text(text::Text {
                    content: &format!("Row {i} · scrolled"),
                    bounds: Size::new(110.0, ROW),
                    size: Pixels(11.0),
                    line_height: text::LineHeight::default(),
                    font: Font::DEFAULT,
                    align_x: text::Alignment::Default,
                    align_y: crate::core::alignment::Vertical::Top,
                    shaping: text::Shaping::Basic,
                    wrapping: text::Wrapping::None,
                })
            })
            .collect()
    }

    /// The image of every row, made once.
    #[cfg(feature = "image")]
    fn images() -> &'static [crate::core::image::Handle] {
        static IMAGES: std::sync::OnceLock<Vec<crate::core::image::Handle>> =
            std::sync::OnceLock::new();

        IMAGES.get_or_init(|| {
            (0..ROWS)
                .map(|i| {
                    let pixels: Vec<u8> = (0..16 * 16)
                        .flat_map(|p| {
                            let (x, y) = (p % 16, p / 16);
                            [(x * 16) as u8, (y * 16) as u8, (i * 6) as u8, 255]
                        })
                        .collect();

                    crate::core::image::Handle::from_rgba(16, 16, pixels)
                })
                .collect()
        })
    }

    /// A list of cards (shadowed quads, text, an image, every fourth one a
    /// horizontally scrolled code block), drawn the way a `Column` inside a
    /// `Scrollable` draws them: only the rows in view. Over it, a layer with
    /// a scroller and a floating bar.
    fn draw(
        renderer: &mut Renderer,
        logical: Size,
        scene: &Scene,
        text: &[crate::graphics::text::Paragraph],
    ) {
        renderer.reset(Rectangle::with_size(logical));

        renderer.fill_quad(
            Quad {
                bounds: Rectangle::with_size(logical),
                ..Quad::default()
            },
            Color::from_rgb(0.12, 0.12, 0.14),
        );

        let list = list(scene);
        let under: Background = match scene.under {
            Under::Opaque => Color::from_rgb(0.2, 0.21, 0.23).into(),
            Under::Gradient => gradient::Linear::new(0.3)
                .add_stop(0.0, Color::from_rgb(0.2, 0.1, 0.3))
                .add_stop(1.0, Color::from_rgb(0.1, 0.3, 0.2))
                .into(),
        };
        renderer.fill_quad(
            Quad {
                bounds: list,
                ..Quad::default()
            },
            under,
        );

        let offset = Vector::new(0.0, scene.offset);
        let visible = list + offset;

        renderer.with_scroll_layer(list, offset, |renderer| {
            for (i, paragraph) in text.iter().enumerate() {
                let row = Rectangle::new(
                    Point::new(list.x, list.y + i as f32 * ROW),
                    Size::new(list.width, ROW),
                );

                if !row.intersects(&visible) {
                    continue;
                }

                let shade = i as f32 / ROWS as f32;

                renderer.fill_quad(
                    Quad {
                        bounds: row.shrink(3.0),
                        border: Border {
                            radius: 4.0.into(),
                            width: 1.0,
                            color: Color::from_rgba(1.0, 1.0, 1.0, 0.3),
                        },
                        shadow: Shadow {
                            color: Color::from_rgba(0.0, 0.0, 0.0, 0.6),
                            offset: Vector::new(0.0, 1.5),
                            blur_radius: 2.5,
                        },
                        ..Quad::default()
                    },
                    Color::from_rgba(
                        0.3 + shade * 0.5,
                        0.4,
                        0.7 - shade * 0.4,
                        0.85,
                    ),
                );

                renderer.fill_paragraph(
                    paragraph,
                    Point::new(row.x + 24.0, row.y + 4.5),
                    Color::WHITE,
                    visible,
                );

                #[cfg(feature = "image")]
                {
                    // The same handle for the same row in every frame, as a
                    // widget keeps it.
                    let handle = images()[i].clone();
                    renderer.draw_image(
                        crate::core::Image::new(handle),
                        Rectangle::new(
                            Point::new(row.x + 5.0, row.y + 3.5),
                            Size::new(15.0, 15.0),
                        ),
                        visible,
                    );
                }

                #[cfg(feature = "svg")]
                renderer.draw_svg(
                    crate::core::svg::Svg::new(crate::core::svg::Handle::from_memory(
                        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4 12h16M12 4v16" stroke="white" stroke-width="3"/><circle cx="12" cy="12" r="6" fill="none" stroke="orange" stroke-width="2"/></svg>"#.as_slice(),
                    )),
                    Rectangle::new(
                        Point::new(row.x + 76.0, row.y + 3.5),
                        Size::new(16.0, 16.0),
                    ),
                    visible,
                );

                if i % 4 == 2 {
                    // A code block: a horizontal scrollable in the row.
                    let code = Rectangle::new(
                        Point::new(row.x + 100.0, row.y + 4.0),
                        Size::new(44.0, ROW - 8.0),
                    );

                    if let Some(code) = code.intersection(&visible) {
                        renderer.with_scroll_layer(
                            code,
                            Vector::new(scene.nested, 0.0),
                            |renderer| {
                                for k in 0..6 {
                                    renderer.fill_quad(
                                        Quad {
                                            bounds: Rectangle::new(
                                                Point::new(
                                                    code.x + k as f32 * 13.0,
                                                    row.y + 6.0,
                                                ),
                                                Size::new(9.0, 9.0),
                                            ),
                                            ..Quad::default()
                                        },
                                        Color::from_rgb(
                                            0.9,
                                            k as f32 / 6.0,
                                            0.2,
                                        ),
                                    );
                                }
                            },
                        );
                    }
                }
            }
        });

        // Drawn over the list: its scroller and a floating bar.
        renderer.with_layer(list.expand(2.0), |renderer| {
            let content = ROWS as f32 * ROW;
            let scroller = Rectangle::new(
                Point::new(
                    list.x + list.width - 5.0,
                    list.y + scene.offset / content * list.height,
                ),
                Size::new(4.0, list.height * list.height / content),
            );

            renderer.fill_quad(
                Quad {
                    bounds: scroller,
                    border: Border {
                        radius: 2.0.into(),
                        ..Border::default()
                    },
                    ..Quad::default()
                },
                Color::from_rgba(1.0, 1.0, 1.0, 0.5),
            );
            renderer.fill_quad(
                Quad {
                    bounds: Rectangle::new(
                        Point::new(list.x + 60.0, list.y + 40.0),
                        Size::new(50.0, 14.0),
                    ),
                    border: Border {
                        radius: 3.0.into(),
                        ..Border::default()
                    },
                    shadow: Shadow {
                        color: Color::from_rgba(0.0, 0.0, 0.0, 0.5),
                        offset: Vector::new(0.0, 2.0),
                        blur_radius: 3.0,
                    },
                    ..Quad::default()
                },
                Color::from_rgb(0.25, 0.26, 0.3),
            );
        });
    }

    fn viewport(scale_factor: f32) -> Viewport {
        Viewport::with_physical_size(SIZE, scale_factor)
    }

    /// Draws `scene` into `buffer` (holding the frame of `last`, if any).
    fn frame(
        renderer: &mut Renderer,
        buffer: &mut [u32],
        scene: &Scene,
        scale_factor: f32,
        last: Option<&[Layer]>,
        text: &[crate::graphics::text::Paragraph],
    ) -> (Vec<Layer>, Redrawn) {
        let viewport = viewport(scale_factor);
        let mut mask = tiny_skia::Mask::new(SIZE.width, SIZE.height).unwrap();

        draw(renderer, viewport.logical_size(), scene, text);

        let redrawn =
            redraw(renderer, buffer, &mut mask, &viewport, BACKGROUND, last);

        (renderer.layers().to_vec(), redrawn)
    }

    /// Draws `from`, then `to` on top of it, and checks the pixels against
    /// `to` drawn from scratch. Returns what the second frame did.
    fn check(from: Scene, to: Scene, scale_factor: f32) -> Redrawn {
        let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0));
        let mut buffer = vec![0u32; (SIZE.width * SIZE.height) as usize];

        let text = paragraphs();

        let (last, _) =
            frame(&mut renderer, &mut buffer, &from, scale_factor, None, &text);
        let (_, redrawn) = frame(
            &mut renderer,
            &mut buffer,
            &to,
            scale_factor,
            Some(&last),
            &text,
        );

        let mut fresh = Renderer::new(Font::DEFAULT, Pixels(16.0));
        let mut expected = vec![0u32; buffer.len()];
        let _ =
            frame(&mut fresh, &mut expected, &to, scale_factor, None, &text);

        if let Some(i) = expected.iter().zip(&buffer).position(|(a, b)| a != b)
        {
            panic!(
                "{from:?} -> {to:?} at {scale_factor}x: pixel ({}, {}) is \
                 {:08x}, expected {:08x} ({} blits)",
                i % SIZE.width as usize,
                i / SIZE.width as usize,
                buffer[i],
                expected[i],
                redrawn.blits.len(),
            );
        }

        redrawn
    }

    const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];

    #[test]
    fn moving_pixels_matches_a_full_repaint() {
        // Down and up, small and large steps, fractional offsets, rows
        // entering and leaving the view.
        let steps = [
            (0.0, 3.0),
            (3.0, 17.5),
            (17.5, 16.8),
            (16.8, 60.25),
            (60.25, 41.0),
            (41.0, 95.4),
            (95.4, 0.0),
        ];

        for scale_factor in SCALES {
            let mut moved = 0;

            for (from, to) in steps {
                let redrawn =
                    check(Scene::at(from), Scene::at(to), scale_factor);

                moved += redrawn.blits.len();
                assert!(!redrawn.full);
            }

            assert!(
                moved >= steps.len() - 1,
                "only {moved} moves at {scale_factor}x"
            );
        }
    }

    #[test]
    fn a_move_repaints_only_a_strip_of_the_list() {
        for scale_factor in SCALES {
            let redrawn = check(Scene::at(20.0), Scene::at(24.0), scale_factor);

            assert_eq!(redrawn.blits.len(), 1, "at {scale_factor}x");

            // Before grouping (which merges small regions this close).
            let text = paragraphs();
            let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0));
            let logical = viewport(scale_factor).logical_size();
            draw(&mut renderer, logical, &Scene::at(20.0), &text);
            let previous = renderer.layers().to_vec();
            draw(&mut renderer, logical, &Scene::at(24.0), &text);
            let plan = plan(&previous, renderer.layers(), scale_factor, SIZE);

            let repainted: f32 = plan.damage.iter().map(Rectangle::area).sum();

            assert!(
                repainted < list(&Scene::at(0.0)).area() / 2.0,
                "{repainted} at {scale_factor}x: {:?}",
                plan.damage
            );
        }
    }

    #[test]
    fn a_nested_scroll_repaints_its_own_area() {
        for scale_factor in SCALES {
            // Only the code blocks scroll.
            let mut to = Scene::at(30.0);
            to.nested = 19.0;
            let _ = check(Scene::at(30.0), to, scale_factor);

            // Both scroll at once.
            let mut to = Scene::at(44.5);
            to.nested = 0.0;
            let _ = check(Scene::at(30.0), to, scale_factor);
        }
    }

    #[test]
    fn a_list_over_a_gradient_is_repainted() {
        for scale_factor in SCALES {
            let mut from = Scene::at(10.0);
            from.under = Under::Gradient;
            let mut to = Scene::at(13.0);
            to.under = Under::Gradient;

            let redrawn = check(from, to, scale_factor);

            assert!(redrawn.blits.is_empty(), "at {scale_factor}x");
        }
    }

    #[test]
    fn a_move_of_the_whole_height_is_repainted() {
        for scale_factor in SCALES {
            let mut from = Scene::at(5.0);
            from.height = 40.0;
            let mut to = Scene::at(5.0 + 40.0);
            to.height = 40.0;

            let redrawn = check(from, to, scale_factor);

            assert!(redrawn.blits.is_empty(), "at {scale_factor}x");

            // One pixel less still moves.
            to.offset = 5.0 + 40.0 - 2.0;
            let redrawn = check(from, to, scale_factor);

            assert_eq!(redrawn.blits.len(), 1, "at {scale_factor}x");
        }
    }

    #[test]
    fn without_a_previous_frame_everything_is_repainted() {
        let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0));
        let mut buffer = vec![0u32; (SIZE.width * SIZE.height) as usize];

        let (_, redrawn) = frame(
            &mut renderer,
            &mut buffer,
            &Scene::at(10.0),
            1.5,
            None,
            &paragraphs(),
        );

        assert!(redrawn.full && redrawn.blits.is_empty());
        assert_eq!(
            redrawn.damage,
            vec![Rectangle::with_size(viewport(1.5).logical_size())]
        );
    }

    #[test]
    fn an_unchanged_frame_does_nothing() {
        for scale_factor in SCALES {
            let redrawn = check(Scene::at(12.0), Scene::at(12.0), scale_factor);

            assert!(redrawn.is_empty(), "at {scale_factor}x");
        }
    }

    #[test]
    fn offsets_are_rounded_per_scrolled_layer() {
        let mut renderer = Renderer::new(Font::DEFAULT, Pixels(16.0));
        draw(
            &mut renderer,
            Size::new(200.0, 150.0),
            &Scene::at(10.3),
            &paragraphs(),
        );

        let layers = renderer.layers();
        let offsets = offsets(layers, 1.25);

        for (layer, offset) in layers.iter().zip(&offsets) {
            assert_eq!(offset.content.x.fract(), 0.0);
            assert_eq!(offset.content.y.fract(), 0.0);

            if layer.scroll.is_some() && layer.scroll_parent.is_some() {
                // A code block: the list's offset, then its own.
                assert_eq!(offset.bounds, Vector::new(0.0, 13.0));
                assert_eq!(offset.content, Vector::new(8.0, 13.0));
            }
        }
    }

    #[test]
    fn apply_moves_pixels_inside_the_rect_only() {
        let width = 6;
        let mut buffer: Vec<u32> = (0..36).collect();

        apply(
            &mut buffer,
            width,
            &Blit {
                rect: [1, 1, 5, 5],
                delta: (0, 2),
            },
        );

        // Rows 3 and 4 of the rect moved up to rows 1 and 2.
        assert_eq!(&buffer[7..11], &[19, 20, 21, 22]);
        assert_eq!(&buffer[13..17], &[25, 26, 27, 28]);
        // Outside the rect nothing moved.
        assert_eq!(buffer[6], 6);
        assert_eq!(buffer[11], 11);
        assert_eq!(&buffer[0..6], &[0, 1, 2, 3, 4, 5]);

        let mut buffer: Vec<u32> = (0..36).collect();
        apply(
            &mut buffer,
            width,
            &Blit {
                rect: [0, 0, 6, 6],
                delta: (-1, -1),
            },
        );

        // Down and right by one.
        assert_eq!(buffer[7], 0);
        assert_eq!(buffer[35], 28);
    }
}
