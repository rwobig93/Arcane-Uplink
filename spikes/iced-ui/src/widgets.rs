use std::collections::VecDeque;
use std::time::{Duration, Instant};

use iced::mouse;
use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::widget::{column, container, progress_bar, row, space, text};
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Theme};

use crate::anim::pulse;
use crate::palette::{with_alpha, NeonPalette};

/// Pulsing "live" dot.
pub fn live_dot<'a, M: 'a>(p: NeonPalette, now: Instant, origin: Instant) -> Element<'a, M> {
    let phase = pulse(now, origin, Duration::from_millis(1600));
    let color = with_alpha(p.success, 0.35 + 0.65 * phase);
    container(space().width(9).height(9))
        .style(p.fill(color, 4.5))
        .into()
}

/// Filled-area line chart over a scrolling sample window.
pub struct Sparkline<'a> {
    pub data: &'a VecDeque<f32>,
    pub min: f32,
    pub max: f32,
    pub color: Color,
    /// 0..1 progress of the slide towards the newest sample.
    pub slide: f32,
    /// Reuses tessellated geometry between redraws; owners clear it when data or colour changes.
    pub cache: Option<&'a canvas::Cache>,
}

impl<M> canvas::Program<M> for Sparkline<'_> {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        match self.cache {
            Some(cache) => vec![cache.draw(renderer, bounds.size(), |frame| self.paint(frame))],
            None => {
                let mut frame = Frame::new(renderer, bounds.size());
                self.paint(&mut frame);
                vec![frame.into_geometry()]
            }
        }
    }
}

impl Sparkline<'_> {
    fn paint(&self, frame: &mut Frame) {
        let size = frame.size();
        let (w, h) = (size.width, size.height);
        let n = self.data.len();
        if n < 2 {
            return;
        }
        let dx = w / (n - 1) as f32;
        let span = (self.max - self.min).max(f32::EPSILON);
        let point = |i: usize, v: f32| {
            let x = ((i as f32 + 1.0 - self.slide) * dx).clamp(0.0, w);
            let y = h - 2.0 - (v - self.min) / span * (h - 4.0);
            Point::new(x, y.clamp(1.0, h - 1.0))
        };

        let line = Path::new(|b| {
            for (i, v) in self.data.iter().enumerate() {
                let pt = point(i, *v);
                if i == 0 {
                    b.move_to(pt);
                } else {
                    b.line_to(pt);
                }
            }
        });
        let area = Path::new(|b| {
            b.move_to(Point::new(0.0, h));
            for (i, v) in self.data.iter().enumerate() {
                b.line_to(point(i, *v));
            }
            b.line_to(Point::new(w, h));
            b.close();
        });
        frame.fill(&area, with_alpha(self.color, 0.16));
        frame.stroke(
            &line,
            Stroke::default().with_color(self.color).with_width(1.6),
        );
    }
}

/// Metric tile: label, value, bar and sparkline. Shared by the dashboard and the widget.
pub struct Tile<'a> {
    pub label: String,
    pub value: String,
    pub fraction: f32,
    pub color: Color,
    pub data: &'a VecDeque<f32>,
    pub range: (f32, f32),
    pub slide: f32,
    pub spark_height: f32,
    /// Label, value and bar on the left with the sparkline beside them, for dense lists.
    pub compact: bool,
    pub cache: Option<&'a canvas::Cache>,
}

impl<'a> Tile<'a> {
    pub fn view<M: 'a>(self, p: NeonPalette) -> Element<'a, M> {
        let spark = Canvas::new(Sparkline {
            data: self.data,
            min: self.range.0,
            max: self.range.1,
            color: self.color,
            slide: self.slide,
            cache: self.cache,
        })
        .width(Length::Fill)
        .height(self.spark_height);
        let head = row![
            text(self.label).size(13).color(p.text_dim),
            space().width(Length::Fill),
            text(self.value).size(15).color(self.color),
        ];
        let bar = progress_bar(0.0..=1.0, self.fraction.clamp(0.0, 1.0))
            .girth(5)
            .style(p.progress(self.color));
        if self.compact {
            return row![
                column![head, bar].spacing(6).width(Length::FillPortion(5)),
                container(spark).width(Length::FillPortion(4)),
            ]
            .spacing(12)
            .align_y(iced::Alignment::Center)
            .into();
        }
        column![head, bar, spark].spacing(6).into()
    }
}
