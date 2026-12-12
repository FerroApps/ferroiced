use crate::Primitive;
use crate::core::renderer::Quad;
use crate::core::{
    self, Background, Color, Point, Rectangle, Svg, Transformation, Vector,
};
use crate::graphics::damage;
use crate::graphics::layer;
use crate::graphics::text::{Editor, Paragraph, Text};
use crate::graphics::{self, Image};

use std::sync::Arc;

pub type Stack = layer::Stack<Layer>;

#[derive(Debug, Clone)]
pub struct Layer {
    pub bounds: Rectangle,
    pub quads: Vec<(Quad, Background)>,
    pub primitives: Vec<Item<Primitive>>,
    pub images: Vec<Image>,
    pub text: Vec<Item<Text>>,
    /// The scroll offset of a scrolled layer (logical pixels, after the
    /// transformation it was recorded with). Its content is kept without
    /// it, in the coordinates of the scrolled content, and moved when drawn.
    pub scroll: Option<Vector>,
    /// The innermost scrolled layer this one is drawn in, if any (an index
    /// into the same frame's layers). Its `bounds` and content move with
    /// that layer's offset (and its ancestors').
    pub scroll_parent: Option<usize>,
}

impl Layer {
    pub fn draw_quad(
        &mut self,
        mut quad: Quad,
        background: Background,
        transformation: Transformation,
    ) {
        quad.bounds = quad.bounds * transformation;
        self.quads.push((quad, background));
    }

    pub fn draw_paragraph(
        &mut self,
        paragraph: &Paragraph,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        let paragraph = Text::Paragraph {
            paragraph: paragraph.downgrade(),
            position,
            color,
            clip_bounds,
            transformation,
        };

        self.text.push(Item::Live(paragraph));
    }

    pub fn draw_editor(
        &mut self,
        editor: &Editor,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        let editor = Text::Editor {
            editor: editor.downgrade(),
            position,
            color,
            clip_bounds,
            transformation,
        };

        self.text.push(Item::Live(editor));
    }

    pub fn draw_text(
        &mut self,
        text: core::Text,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        let text = Text::Cached {
            content: text.content,
            bounds: Rectangle::new(position, text.bounds) * transformation,
            color,
            size: text.size * transformation.scale_factor(),
            line_height: text.line_height.to_absolute(text.size)
                * transformation.scale_factor(),
            font: text.font,
            align_x: text.align_x,
            align_y: text.align_y,
            shaping: text.shaping,
            clip_bounds: clip_bounds * transformation,
        };

        self.text.push(Item::Live(text));
    }

    pub fn draw_text_raw(
        &mut self,
        raw: graphics::text::Raw,
        transformation: Transformation,
    ) {
        let raw = Text::Raw {
            raw,
            transformation,
        };

        self.text.push(Item::Live(raw));
    }

    pub fn draw_text_group(
        &mut self,
        text: Vec<Text>,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        self.text
            .push(Item::Group(text, clip_bounds, transformation));
    }

    pub fn draw_text_cache(
        &mut self,
        text: Arc<[Text]>,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        self.text
            .push(Item::Cached(text, clip_bounds, transformation));
    }

    pub fn draw_image(&mut self, image: Image, transformation: Transformation) {
        match image {
            Image::Raster {
                image,
                bounds,
                clip_bounds,
            } => {
                self.draw_raster(image, bounds, clip_bounds, transformation);
            }
            Image::Vector {
                svg,
                bounds,
                clip_bounds,
            } => {
                self.draw_svg(svg, bounds, clip_bounds, transformation);
            }
        }
    }

    pub fn draw_raster(
        &mut self,
        image: core::Image,
        bounds: Rectangle,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        let image = Image::Raster {
            image: core::Image {
                border_radius: image.border_radius
                    * transformation.scale_factor(),
                ..image
            },
            bounds: bounds * transformation,
            clip_bounds: clip_bounds * transformation,
        };

        self.images.push(image);
    }

    pub fn draw_svg(
        &mut self,
        svg: Svg,
        bounds: Rectangle,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        let svg = Image::Vector {
            svg,
            bounds: bounds * transformation,
            clip_bounds: clip_bounds * transformation,
        };

        self.images.push(svg);
    }

    pub fn draw_primitive_group(
        &mut self,
        primitives: Vec<Primitive>,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        self.primitives.push(Item::Group(
            primitives,
            clip_bounds * transformation,
            transformation,
        ));
    }

    pub fn draw_primitive_cache(
        &mut self,
        primitives: Arc<[Primitive]>,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        self.primitives.push(Item::Cached(
            primitives,
            clip_bounds * transformation,
            transformation,
        ));
    }

    /// The damage between two versions of a layer, in the coordinates of
    /// its content (not clipped to its bounds).
    ///
    /// Each list is lined up with [`damage::aligned`], so content that
    /// enters or leaves a scrolled list damages only itself.
    pub fn damage(previous: &Self, current: &Self) -> Vec<Rectangle> {
        if previous.bounds != current.bounds {
            return vec![previous.bounds, current.bounds];
        }

        let mut damage = damage::aligned(
            &previous.quads,
            &current.quads,
            |quad| vec![quad_bounds(quad)],
            |(quad_a, background_a), (quad_b, background_b)| {
                quad_a == quad_b && background_a == background_b
            },
            |a, b| vec![quad_bounds(a), quad_bounds(b)],
        );

        let text = damage::aligned(
            &previous.text,
            &current.text,
            text_bounds,
            same_text,
            |text_a, text_b| {
                if text_a.transformation() != text_b.transformation() {
                    return text_bounds(text_a)
                        .into_iter()
                        .chain(text_bounds(text_b))
                        .collect();
                }

                damage::list(
                    text_a.as_slice(),
                    text_b.as_slice(),
                    |text| {
                        text.visible_bounds()
                            .into_iter()
                            .map(|bounds| bounds * text_a.transformation())
                            .collect()
                    },
                    |text_a, text_b| text_a == text_b,
                )
            },
        );

        let primitives = damage::aligned(
            &previous.primitives,
            &current.primitives,
            primitive_bounds,
            same_primitive,
            |a, b| {
                primitive_bounds(a)
                    .into_iter()
                    .chain(primitive_bounds(b))
                    .collect()
            },
        );

        let images = damage::aligned(
            &previous.images,
            &current.images,
            |image| vec![image_bounds(image)],
            Image::eq,
            |a, b| vec![image_bounds(a), image_bounds(b)],
        );

        damage.extend(text);
        damage.extend(primitives);
        damage.extend(images);
        damage
    }

    /// What the layer draws: the union of its primitives' bounds, in the
    /// coordinates of its content (not clipped to `bounds`, which a
    /// scrolled layer keeps in its parent's). `None` when it draws nothing.
    pub fn extent(&self) -> Option<Rectangle> {
        self.parts(|_| {})
    }

    /// Calls `quad` with every quad, in drawing order (quads first), and
    /// returns the [`extent`](Self::extent).
    pub(crate) fn parts(
        &self,
        mut quad: impl FnMut(&(Quad, Background)),
    ) -> Option<Rectangle> {
        let mut extent: Option<Rectangle> = None;
        let mut add = |bounds: Rectangle| {
            extent = Some(extent.map_or(bounds, |e| e.union(&bounds)));
        };

        for item in &self.quads {
            quad(item);
            add(quad_bounds(item));
        }

        self.primitives
            .iter()
            .flat_map(primitive_bounds)
            .for_each(&mut add);
        self.images.iter().map(image_bounds).for_each(&mut add);
        self.text.iter().flat_map(text_bounds).for_each(&mut add);

        extent
    }

    /// The area each primitive of the layer damages, in the coordinates of
    /// its content.
    pub(crate) fn item_bounds(&self) -> impl Iterator<Item = Rectangle> {
        self.quads
            .iter()
            .map(quad_bounds)
            .chain(self.primitives.iter().flat_map(primitive_bounds))
            .chain(self.images.iter().map(image_bounds))
            .chain(self.text.iter().flat_map(text_bounds))
    }

    /// The area everything the layer draws except its quads paints.
    pub(crate) fn other_bounds(&self) -> impl Iterator<Item = Rectangle> {
        self.primitives
            .iter()
            .flat_map(primitive_bounds)
            .chain(self.images.iter().map(Image::bounds))
            .chain(self.text.iter().flat_map(text_bounds))
    }
}

/// The area a quad paints, shadow included (moving a shadowed quad must
/// not leave its old shadow behind), with a pixel of margin.
pub(crate) fn quad_bounds((quad, _): &(Quad, Background)) -> Rectangle {
    quad_paint_bounds(quad).expand(1.0)
}

/// The area a quad paints, shadow included.
pub(crate) fn quad_paint_bounds(quad: &Quad) -> Rectangle {
    if quad.shadow.color.a > 0.0 {
        quad.bounds.union(&crate::engine::shadow_bounds(quad))
    } else {
        quad.bounds
    }
}

fn text_bounds(item: &Item<Text>) -> Vec<Rectangle> {
    item.as_slice()
        .iter()
        .filter_map(Text::visible_bounds)
        .map(|bounds| bounds * item.transformation())
        .collect()
}

fn same_text(a: &Item<Text>, b: &Item<Text>) -> bool {
    match (a, b) {
        (Item::Live(a), Item::Live(b)) => a == b,
        (Item::Group(a, clip_a, t_a), Item::Group(b, clip_b, t_b)) => {
            clip_a == clip_b && t_a == t_b && a == b
        }
        (Item::Cached(a, clip_a, t_a), Item::Cached(b, clip_b, t_b)) => {
            clip_a == clip_b && t_a == t_b && (Arc::ptr_eq(a, b) || a == b)
        }
        _ => false,
    }
}

fn primitive_bounds(item: &Item<Primitive>) -> Vec<Rectangle> {
    match item {
        Item::Live(primitive) => vec![primitive.visible_bounds()],
        Item::Group(primitives, group_bounds, transformation) => primitives
            .as_slice()
            .iter()
            .map(Primitive::visible_bounds)
            .map(|bounds| bounds * *transformation)
            .filter_map(|bounds| bounds.intersection(group_bounds))
            .collect(),
        Item::Cached(_primitives, bounds, _transformation) => vec![*bounds],
    }
}

fn same_primitive(a: &Item<Primitive>, b: &Item<Primitive>) -> bool {
    match (a, b) {
        (
            Item::Cached(cache_a, bounds_a, transformation_a),
            Item::Cached(cache_b, bounds_b, transformation_b),
        ) => {
            Arc::ptr_eq(cache_a, cache_b)
                && bounds_a == bounds_b
                && transformation_a == transformation_b
        }
        _ => false,
    }
}

fn image_bounds(image: &Image) -> Rectangle {
    image.bounds().expand(1.0)
}

impl Default for Layer {
    fn default() -> Self {
        Self {
            bounds: Rectangle::INFINITE,
            quads: Vec::new(),
            primitives: Vec::new(),
            text: Vec::new(),
            images: Vec::new(),
            scroll: None,
            scroll_parent: None,
        }
    }
}

impl graphics::Layer for Layer {
    fn with_bounds(bounds: Rectangle) -> Self {
        Self {
            bounds,
            ..Self::default()
        }
    }

    fn bounds(&self) -> Rectangle {
        self.bounds
    }

    fn flush(&mut self) {}

    fn resize(&mut self, bounds: Rectangle) {
        self.bounds = bounds;
    }

    fn reset(&mut self) {
        self.bounds = Rectangle::INFINITE;
        self.scroll = None;
        self.scroll_parent = None;

        self.quads.clear();
        self.primitives.clear();
        self.text.clear();
        self.images.clear();
    }

    fn start(&self) -> usize {
        if !self.quads.is_empty() {
            return 1;
        }

        if !self.primitives.is_empty() {
            return 2;
        }

        if !self.images.is_empty() {
            return 3;
        }

        if !self.text.is_empty() {
            return 4;
        }

        usize::MAX
    }

    fn end(&self) -> usize {
        if !self.text.is_empty() {
            return 4;
        }

        if !self.images.is_empty() {
            return 3;
        }

        if !self.primitives.is_empty() {
            return 2;
        }

        if !self.quads.is_empty() {
            return 1;
        }

        0
    }

    fn merge(&mut self, layer: &mut Self) {
        self.quads.append(&mut layer.quads);
        self.primitives.append(&mut layer.primitives);
        self.text.append(&mut layer.text);
        self.images.append(&mut layer.images);
    }
}

#[derive(Debug, Clone)]
pub enum Item<T> {
    Live(T),
    Group(Vec<T>, Rectangle, Transformation),
    Cached(Arc<[T]>, Rectangle, Transformation),
}

impl<T> Item<T> {
    pub fn transformation(&self) -> Transformation {
        match self {
            Item::Live(_) => Transformation::IDENTITY,
            Item::Group(_, _, transformation)
            | Item::Cached(_, _, transformation) => *transformation,
        }
    }

    pub fn clip_bounds(&self) -> Rectangle {
        match self {
            Item::Live(_) => Rectangle::INFINITE,
            Item::Group(_, clip_bounds, _)
            | Item::Cached(_, clip_bounds, _) => *clip_bounds,
        }
    }

    pub fn as_slice(&self) -> &[T] {
        match self {
            Item::Live(item) => std::slice::from_ref(item),
            Item::Group(group, _, _) => group.as_slice(),
            Item::Cached(cache, _, _) => cache,
        }
    }
}
