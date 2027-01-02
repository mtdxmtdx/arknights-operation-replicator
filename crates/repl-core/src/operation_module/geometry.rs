use super::ModuleResult;
use crate::{
    tile::{tile_world_pos, world_to_screen},
    Level, Point, TileProjection, Viewport,
};
use serde_json::Value;

pub fn pair(value: &Value) -> ModuleResult<Point> {
    let [x, y]: [i32; 2] = serde_json::from_value(value.clone())
        .map_err(|_| format!("需要整数坐标 [x,y]，收到 {value}"))?;
    Ok(Point::new(x, y))
}

pub fn tile(value: &Value) -> ModuleResult<Point> {
    let p = pair(value)?;
    if p.x < 0 || p.y < 0 {
        return Err(format!("非法格 {p}"));
    }
    Ok(p)
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Formation {
    pub mirror: bool,
    pub rotation: u16,
}
impl Formation {
    pub fn position(self, anchor: Point, offset: Point) -> ModuleResult<Point> {
        let (mut x, mut y) = (i64::from(offset.x), i64::from(offset.y));
        if self.mirror {
            x = -x;
        }
        if !matches!(self.rotation, 0 | 90 | 180 | 270) {
            return Err("旋转只能是 0、90、180 或 270 度".into());
        }
        for _ in 0..self.rotation / 90 {
            (x, y) = (-y, x);
        }
        let coordinate = |base: i32, delta: i64| {
            i32::try_from(i64::from(base) + delta).map_err(|_| "阵型坐标溢出")
        };
        Ok(Point::new(
            coordinate(anchor.x, x)?,
            coordinate(anchor.y, y)?,
        ))
    }
    pub fn direction(self, dir: &str) -> ModuleResult<&'static str> {
        let directions = [
            ("Up", Point::UP),
            ("Right", Point::RIGHT),
            ("Down", Point::DOWN),
            ("Left", Point::LEFT),
            ("None", Point::ZERO),
        ];
        let offset = directions
            .iter()
            .find(|(name, _)| *name == dir)
            .ok_or_else(|| format!("未知方向 {dir}"))?
            .1;
        let rotated = self.position(Point::ZERO, offset)?;
        Ok(directions.iter().find(|(_, p)| *p == rotated).unwrap().0)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Hit {
    pub location: Point,
    pub outline: [Point; 4],
}

/// 在正常视角按地形高度逐格投影。任何格子的边缘或重叠都不猜测。
pub fn hit_test(level: &Level, viewport: &Viewport, client: Point) -> ModuleResult<Hit> {
    let point = viewport.client_to_field(client);
    let content = viewport.content_rect();
    if client.x < content.x
        || client.y < content.y
        || client.x >= content.x + content.width
        || client.y >= content.y + content.height
        || !(20..1260).contains(&point.x)
        || !(96..560).contains(&point.y)
        || (point.x > 1080 && point.y > 460)
    {
        return Err("鼠标在黑边、画面外或界面遮挡区域，请手选".into());
    }
    if TileProjection::compute(level, (0., 0.)).has_multi_stages || level.view.len() != 2 {
        return Err("多阶段或未知镜头，请手选".into());
    }
    let mut hit = None;
    for location in level.locations() {
        let [x, y, z] = tile_world_pos(level, location).ok_or("地图缺格")?;
        let outline = [(-0.5, 0.5), (0.5, 0.5), (0.5, -0.5), (-0.5, -0.5)]
            .map(|(dx, dy)| world_to_screen(level, [x + dx, y + dy, z], false, [0.; 3]));
        let mut distance = f64::INFINITY;
        for i in 0..4 {
            let a = outline[i];
            let b = outline[(i + 1) % 4];
            let dx = f64::from(b.x) - f64::from(a.x);
            let dy = f64::from(b.y) - f64::from(a.y);
            let cross = dx * (f64::from(point.y) - f64::from(a.y))
                - dy * (f64::from(point.x) - f64::from(a.x));
            distance = distance.min(cross / dx.hypot(dy).max(1.));
        }
        if distance < -2. {
            continue;
        }
        if distance <= 3. || hit.is_some() {
            return Err("鼠标靠近格线或高低台重叠，请手选".into());
        }
        hit = Some(Hit { location, outline });
    }
    hit.ok_or_else(|| "鼠标未命中可见格，请手选".into())
}
