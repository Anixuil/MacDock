//! Bottom Dock controls. Layout and hit testing share the same DIP rectangles.
use crate::gfx;
use windows::Win32::Foundation::RECT;
use tiny_skia::{Color,FillRule,FilterQuality,Paint,PathBuilder,Pattern,Pixmap,PixmapMut,Point,SpreadMode,Stroke,Transform};

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(super) enum Button { Previous, PlayPause, Next, Desktop, Overview, Heart, Snip, Lock, System }
use Button::*;

impl Button {
    pub(super) fn run(self,media:Option<&crate::widget_data::Media>) {
        match self {
            System=>{},
            Previous => crate::widget_data::music_cmd(0,media),
            PlayPause => crate::widget_data::music_cmd(1,media),
            Next => crate::widget_data::music_cmd(2,media),
            Heart => crate::widget_data::toggle_heart(media),
            Desktop => {
                use windows::Win32::UI::Input::KeyboardAndMouse::*;
                // Never turn Win+D into Win+Ctrl+D (new virtual desktop).
                if [VK_SHIFT,VK_MENU,VK_CONTROL,VK_LWIN,VK_RWIN].iter()
                    .all(|k| unsafe {GetAsyncKeyState(k.0 as i32)>=0}) {
                    crate::toggle_desktop();
                }
            }
            Overview => crate::overview::open(),
            Snip => crate::shell::launch("ms-screenclip:"),
            Lock => {
                // Keep the modal prompt out of the dock's input handler.
                let _=std::thread::Builder::new().name("confirm-lock".into()).spawn(||unsafe{
                    use windows::Win32::UI::WindowsAndMessaging::*;
                    use windows::core::w;
                    if MessageBoxW(windows::Win32::Foundation::HWND::default(),w!("现在锁定电脑吗？"),
                        w!("Dock"),MB_OKCANCEL|MB_DEFBUTTON2|MB_TOPMOST)==IDOK {
                        let _=windows::Win32::System::Shutdown::LockWorkStation();
                    }
                });
            }
        }
    }
}

#[derive(Clone,Copy)]
pub(super) struct Layout {
    left:f64, right:f64, cy:f64, pitch:f64, height:f64, free:f64, room:f64, extra:f64, wing:f64, rise:f64, compact:bool, weights:[f32;4], status:f64,solo:bool,
}

impl Layout {
    pub(super) fn new(width:f64, cy:f64, plate_h:f64, free:f64) -> Option<Self> {
        let height=plate_h.clamp(34.,64.);
        let pitch=(height-4.).min(44.);
        let inset=((free-3.*pitch-12.)*0.32).clamp(12.,22.);
        if free<inset+3.*pitch+26. {return None;}
        let anchor=free-8.;
        Some(Self {left:anchor-3.*pitch-12.,right:width-anchor,cy,pitch,height,free,room:free-3.*pitch-36.,extra:0.,wing:0.,rise:0.,compact:false,weights:[1.;4],status:0.,solo:false})
    }

    pub(super) fn for_dock(width:f64,cy:f64,h:f64,free:f64,weights:[f32;4],status:bool)->Option<Self>{
        if !status{return Self::new(width,cy,h,free).map(|l|l.actions(weights))}
        if free<88.{return None}
        let mut l=Self::new(width,cy,h,free.max(220.))?;
        l.solo=Self::new(width,cy,h,free).is_none();
        l.free=free;
        l.right=width-free+8.;
        l.weights=weights;
        let buttons=weights.iter().filter(|&&v|v>0.).count().min(2) as f64*l.pitch;
        l.status=if free>=242.+buttons{212.}else{58.};
        if free<l.status+buttons+30.{l.weights=[0.;4];}
        Some(l)
    }
    pub(super) fn compact_status(self)->bool{self.status<100.}
    pub(super) fn segment(self,x:f64)->usize{
        if x-self.right<24.{return MENU_SEGMENT}
        if self.compact_status(){return 0}
        (((x-self.right-64.)/30.).floor() as i32+1).clamp(0,5) as usize
    }
    pub fn wave_visible(self)->bool {self.extra>=118. && self.height>=43.}

    pub(super) fn can_expand(self)->bool {self.room>=48.}

    pub(super) fn expanded(mut self,available:bool)->Self {
        if self.solo{return self}
        if !available {
            self.compact=true;
            self.left+=self.pitch*0.54;
        }
        if available && self.can_expand() {
            self.extra=self.room.min(172.);
            self.left-=self.extra;
        }
        self
    }

    pub(super) fn actions(mut self,weights:[f32;4])->Self {self.weights=weights;self}
    fn spaces(self)->[f32;4]{
        let mut n=0;
        self.weights.map(|v|{
            if v>0. {n+=1;}
            if n<=2 {v}else{v*(self.wing as f32*2.-(n-3) as f32).clamp(0.,1.)}
        })
    }
    pub fn extend(mut self,t:f32)->Self {
        if self.free>=self.status+self.weights.iter().filter(|&&x|x>0.).count() as f64*self.pitch+36. {self.wing=t.clamp(0.,1.025) as f64;}
        self
    }

    pub fn lift(mut self,t:f32)->Self {
        let room=(self.cy-self.height*0.5-4.).min(94.);
        if room>=58. && self.extra>0. && self.height>=43. {
            self.rise=room*t.clamp(0.,1.) as f64;
        }
        self
    }

    // Reserve the bottom row for controls, including their hover and hit areas.
    fn player_header(self)->(f32,Option<(f32,f32)>) {
        let room=(self.cy-self.height*0.5-4.).clamp(58.,94.) as f32;
        let scale=((room-13.)/78.).min(1.);
        let y=self.rise as f32-9.;
        let alpha=((y-76.*scale)/2.).clamp(0.,1.);
        (scale,(alpha>0.).then_some((y,alpha)))
    }

    fn spacing(self,idx:usize)->f64 {
        if idx==0 && self.compact {self.pitch*0.82}
        else if idx==0 && self.extra>0. {self.pitch.min(((self.pitch*3.+self.extra-2.*self.height)/3.).max(24.))}
        else {self.pitch}
    }

    fn width(self,idx:usize)->f64 {
        if idx==0 {12.+(if self.extra>0. {self.pitch}else{self.spacing(0)})*3.+self.extra}
        else{let n=self.spaces().iter().sum::<f32>() as f64;if self.status>0.{self.status+12.+self.pitch*n}else{12.*n.min(1.)+self.pitch*n}}
    }

    pub fn over_heart(self,x:f64,y:f64)->bool {
        self.extra>0. && (x-self.left-self.width(0)+self.height*0.46).hypot(y-self.cy)<=self.height*0.37
    }

    pub fn over_song(self,x:f64,y:f64)->bool {
        self.extra>0. && (self.cy-self.height*0.5-self.rise..=self.cy+self.height*0.5).contains(&y)
            && (self.left..=self.free-8.).contains(&x)
    }

    pub fn light_at(self,x:f64,y:f64)->Option<(usize,f32,f32)> {
        if self.over_song(x,y) {
            return Some((0,(x-self.left) as f32,(y-self.cy+self.height*0.5+self.rise) as f32));
        }
        if (y-self.cy).abs()>self.height*0.5 {return None}
        for (idx,(start,_)) in self.groups().into_iter().enumerate(){
            if idx==0 && self.solo{continue}
            let left=if idx==0 {self.left}else{start};
            let width=self.width(idx);
            if (left..=left+width).contains(&x) {
                return Some((idx,(x-left) as f32,(y-self.cy+self.height*0.5) as f32))
            }
        }
        None
    }

    fn transport(self)->f64 {
        if self.extra==0. {0.} else {(self.width(0)-12.-3.*self.spacing(0))*0.5}
    }

    fn groups(self)->[(f64,&'static [Button]);2] {
        [(self.left+self.transport(),&[Previous,PlayPause,Next]),(self.right,if self.wing>0. || self.weights!=[1.;4] {&[Desktop,Overview,Snip,Lock]}else{&[Desktop,Overview]})]
    }

    pub(super) fn hit(self,x:f64,y:f64)->Option<Button> {
        if (y-self.cy).abs()>self.height*0.5-2. {return None;}
        for (idx,(start,buttons)) in self.groups().into_iter().enumerate() {
            if idx==0 && self.solo{continue}
            if idx==1 && self.status>0. && x>=start && x<start+self.status+6.{return Some(System)}
            let dx=x-start-6.-if idx==1{self.status}else{0.};
            if dx>=0. {
                if idx==1 {
                    let mut end=0.;
                    for (i,space) in self.spaces().into_iter().enumerate(){
                        end+=space as f64*self.pitch;
                        if dx<end{return buttons.get(i).copied().filter(|_|space>=0.99 && (i<2 || self.wing>=0.99 || self.weights[..i].iter().filter(|&&x|x>0.).count()<2))}
                    }
                    continue;
                }
                let i=(dx/self.spacing(idx)) as usize;
                if let Some(&b)=buttons.get(i) {return Some(b);}
            }
        }
        None
    }
}

type Tint=Option<(u8,u8,u8,u8)>;

#[derive(Clone, Copy, PartialEq)]
struct Key {
    x:i32,y:i32,w:u32,h:u32,dpi:u32,extra:u32,scene:u64,track:u64,
    scene_origin:Option<(u32,u32)>,
    tint:Tint,
}

impl Key {
    /// 层的坐标均在窗口位图内。升降时还要擦掉原位置的文字和抗锯齿边缘。
    fn dirty_rect(self, player: bool, width:u32, height:u32) -> Option<RECT> {
        let right = self.x + self.w as i32;
        let bottom = self.y + self.h as i32;
        if self.x < 0 || self.y < 0 || right > width as i32 || bottom > height as i32 {
            return None;
        }
        let dpi = f32::from_bits(self.dpi);
        let text_height = if player && self.extra != 0 { (84. * dpi).ceil() as i32 } else { 0 };
        Some(RECT {
            left: self.x,
            top: self.y,
            right: if player {right} else {(right + (22. * dpi).ceil() as i32).min(width as i32)},
            bottom: (bottom.max(self.y + text_height) + 1).min(height as i32),
        })
    }
}

/// 调用方先用 dirty_rect 检查范围。裁剪到窗口边缘后，旧像素清除、快照和恢复使用同一组行。
fn control_rows(bytes: &mut [u8], stride: usize, rect: RECT) -> impl Iterator<Item=&mut [u8]> {
    let (left,right)=(rect.left as usize*4,rect.right as usize*4);
    bytes[rect.top as usize*stride..rect.bottom as usize*stride]
        .chunks_exact_mut(stride).map(move |row| &mut row[left..right])
}

#[derive(Clone,Copy,PartialEq)]
struct GroupFrame {
    glass: Key,
    bounds: RECT,
    beat: u64,
}

/// 扫过中间图标时两侧控件通常保持不变。只缓存透明区域上的完整成品，保留同一块存储供下一次节拍复用。
#[derive(Default)]
struct RestingGroup {
    stamp: Option<GroupFrame>,
    pixels: Vec<u8>,
}

impl RestingGroup {
    const MAX_BYTES: usize = 512 * 1024;

    /// 控件可能因小屏、拖动或标签遮挡而与其他内容重叠。目标区域已有任何像素时仍按原顺序混合。
    fn can_reuse(pm:&mut PixmapMut, rect:RECT) -> bool {
        const ZERO: [u8; 4096]=[0;4096];
        let stride=pm.width() as usize*4;
        let span=(rect.right-rect.left) as usize*4;
        if span*(rect.bottom-rect.top) as usize>Self::MAX_BYTES {return false;}
        control_rows(pm.data_mut(),stride,rect).all(|row|row.chunks(ZERO.len()).all(|c|c==&ZERO[..c.len()]))
    }

    fn capture(&mut self, pm:&mut PixmapMut, frame:GroupFrame) {
        let rect=frame.bounds;
        let stride=pm.width() as usize*4;
        let span=(rect.right-rect.left) as usize*4;
        let len=span*(rect.bottom-rect.top) as usize;
        self.pixels.clear();
        self.pixels.reserve_exact(len);
        for row in control_rows(pm.data_mut(),stride,rect) {
            self.pixels.extend_from_slice(row);
        }
        self.stamp=Some(frame);
    }

    fn restore(&self, pm:&mut PixmapMut, frame:GroupFrame) -> bool {
        if self.stamp!=Some(frame) {return false;}
        let rect=frame.bounds;
        let stride=pm.width() as usize*4;
        let span=(rect.right-rect.left) as usize*4;
        for (row,stored) in control_rows(pm.data_mut(),stride,rect).zip(self.pixels.chunks_exact(span)) {
            row.copy_from_slice(stored);
        }
        true
    }
}

#[derive(Default)]
pub(super) struct Panels {
    layers:[Option<(Key,Pixmap,[bool;4],bool)>;2],
    resting:[RestingGroup;2],
    status_ink:Option<((u32,u32,bool,bool),Pixmap)>,
    caption:Option<Pixmap>,
    outgoing:Option<Pixmap>,
    detail:Option<(usize,Pixmap)>,
    cover_cache:CoverCache,
    pub inside:bool,
    status:Option<(u16,u16,u16,u16,Option<(u8,bool,bool)>,Option<crate::menubar::Net>)>,
    pub widths:Option<[f32;4]>,
    pointer:Option<(usize,f32,f32)>,
    lights:[(f32,f32,f32);2],
    edge:[f32;2],target_edge:[f32;2],
    accent:[u8;3],
    old_accent:[u8;3],
    pending_skip:Option<(std::time::Instant,f32)>,
    caption_key:Option<(u64,u32,u32,u32,bool)>,
    mini:Option<((u64,u32,u32,bool,u64,u64,u32),Pixmap)>,
    motion:Motion,
    pub revision:u64,
    // 音乐卡和快捷区分别失效，节拍只影响前者。
    dirty:[bool;2],
    painted_beat:u64,
    pub beat_period_ms:u32,
    pub beat:u64,
    previous:Option<std::sync::Arc<Pixmap>>,
    pub listening:bool,
    pub track:u64,
    pub media:Option<crate::widget_data::Media>,
}

#[derive(Default)]
struct Motion {
    dwell:f32, lift:f32, speed:f32, direction:f32,
    hot:[f32;8], press:[f32;8], wing:f32, velocity:f32, hold:f32, love:f32, ambient:f32, tint:f32, play:f32, reveal:f32, controls:f32,
}

fn approach(v:&mut f32,on:bool,rate:f32)->bool {
    let goal=if on {1.} else {0.};
    if *v==goal {return false;}
    *v=goal+(*v-goal)*rate;
    if (*v-goal).abs()<0.004 {*v=goal;}
    true
}

// Sample a fixed grid once per cover. Prioritise saturated midtones over borders.
fn palette(art:Option<&Pixmap>)->[u8;3] {
    let mut rgb=[0u32;3];
    let mut weight=0;
    if let Some(p)=art {
        for y in 0..10 {
            for x in 0..10 {
                let i=(((2*y+1)*p.height()/20)*p.width()+(2*x+1)*p.width()/20) as usize*4;
                let c=&p.data()[i..i+4];
                if c[3]<180 {continue}
                let hi=*c[..3].iter().max().unwrap();
                let lo=*c[..3].iter().min().unwrap();
                let w=((hi-lo) as u32).pow(2)/64;
                for n in 0..3 {rgb[n]+=w*c[2-n] as u32;}
                weight+=w;
            }
        }
    }
    if weight<60 {return [118,177,249]}
    let peak=*rgb.iter().max().unwrap();
    rgb.map(|v|(24+(v as u64*220/peak as u64)) as u8)
}

// Work on the cached BGRA glass only. Leave the rim dense and let the
// compositor transmit a fraction of the live scene through the middle.
pub(super) fn transmit(p:&mut Pixmap) {
    let (w,h)=(p.width() as usize,p.height() as usize);
    // 透射率只取决于像素到最近边缘的距离。每行中段共用同一增益，左右边缘对称。
    let gain = |distance:usize| {
        let t = (distance as f32 / h as f32 * 6.).min(1.);
        246 - (36. * t * t * (3. - 2. * t)) as u16
    };
    let scale = |bytes:&mut [u8], factor:u16| {
        for c in bytes { *c = ((*c as u16 * factor + 128) >> 8) as u8; }
    };
    let rim = h.div_ceil(6).min(w / 2);
    for (j,row) in p.data_mut().chunks_exact_mut(w*4).enumerate() {
        let edge = j.min(h - 1 - j).min(rim);
        let (left, rest) = row.split_at_mut(edge * 4);
        let (middle, right) = rest.split_at_mut((w - 2 * edge) * 4);
        scale(middle,gain(edge));
        for (i,(a,b)) in left.chunks_exact_mut(4).zip(right.rchunks_exact_mut(4)).enumerate() {
            let factor = gain(i);
            scale(a,factor);
            scale(b,factor);
        }
    }
}

// Refract the interior only. The capsule silhouette and its anti-aliased
// rim must remain aligned with the unwarped outline painted above it.
// Traversal starts outside, so interpolation never reads a displaced pixel.
pub(super) fn shoulder(pm:&mut PixmapMut,rect:(i32,i32,i32,i32),right:bool,power:f32,radius:f32) {
    let (x,y,w,h)=rect;
    if power<=0. || w<8 || h<8 {return;}
    let (sw,sh)=(pm.width() as i32,pm.height() as i32);
    let reach=(h*2/3).min(w/2);
    let sign=if right {-1}else{1};
    let origin=if right {x+w-1}else{x};
    let data=pm.data_mut();
    for j in y.max(0)..(y+h).min(sh) {
        // Intersect this scanline with a concentric inset rounded rectangle.
        let row=(j-y) as f32+0.5;
        let edge=row.min(h as f32-row);
        let pad=(h as f32*0.052).max(2.);
        if edge<=pad {continue;}
        let r=radius.min(h as f32*0.5).min(w as f32*0.5).max(pad);
        let dy=(r-edge).max(0.);
        let inset=r-((r-pad).powi(2)-dy*dy).max(0.).sqrt();
        let v=row/h as f32;
        let lobe=(1.-((v-0.5)*2.).powi(2)).max(0.);
        let bend=h as f32*0.23*lobe*(1.-lobe)*power.clamp(0.,1.);
        if bend<0.04 {continue;}
        for i in 0..reach {
            let dest=origin+sign*i;
            let u=((i as f32+0.5-inset)/(reach as f32-inset).max(1.)).clamp(0.,1.);
            if u<=0. {continue;}
            let shift=bend*(4.*u*(1.-u)).powi(2);
            let src=dest+sign*shift.floor() as i32;
            if !(0..sw).contains(&dest) || !(0..sw).contains(&src) || !(0..sw).contains(&(src+sign)) {continue;}
            let a=((j*sw+dest)*4) as usize;
            let b=((j*sw+src)*4) as usize;
            let c=((j*sw+src+sign)*4) as usize;
            let k=(shift.fract()*256.) as u32;
            for n in 0..3 {
                data[a+n]=(((data[b+n] as u32*(256-k)+data[c+n] as u32*k+128)>>8) as u8).min(data[a+3]);
            }
        }
    }
}

/// 反光只影响左侧五倍板高。分段复用各列衰减，保留每个像素的原始透明度。
pub(super) fn spill(pm: &mut PixmapMut, rect: (i32,i32,i32,i32), light: [u8;4]) {
    let [red, green, blue, strength] = light;
    let (x, y, w, h) = rect;
    if strength == 0 || h < 1 || w < 1 { return; }
    let (sw, sh) = (pm.width() as i32, pm.height() as i32);
    let reach = (h * 5).min(w);
    let (left, right) = (x.max(0), (x + reach).min(sw));
    let (top, bottom) = (y.max(0), (y + h).min(sh));
    if left >= right || top >= bottom { return; }

    let data = pm.data_mut();
    let mut falloff = [0.0_f32; 768];
    for start in (left..right).step_by(falloff.len()) {
        let count = ((right - start) as usize).min(falloff.len());
        let span = &mut falloff[..count];
        for (i, value) in span.iter_mut().enumerate() {
            *value = 1. - (start - x + i as i32) as f32 / reach as f32;
        }
        for j in top..bottom {
            let v = ((j - y) as f32 + 0.5) / h as f32;
            let rim = (1. - v.min(1. - v) * 6.).max(0.);
            let power = strength as f32 * (0.35 + 0.24*v + 0.95*rim*rim);
            // 单调衰减到系数不足 1 后，截断值都是 0。保持原乘法顺序以免临界值改变。
            let active = span.partition_point(|&t| power*t*t >= 1.);
            let offset = (j * sw + start) as usize * 4;
            let row = &mut data[offset..offset + active*4];
            for (pixel, &t) in row.chunks_exact_mut(4).zip(span.iter()) {
                let k = ((power*t*t) as u16).min(256);
                let alpha = u16::from(pixel[3]);
                // 两个权重之和为 256，含舍入的最大值为 255*256+128，u16 足够。
                for (c, color) in [blue, green, red].into_iter().enumerate() {
                    let dst = u16::from(pixel[c]);
                    let src = u16::from(color) * alpha / 255;
                    pixel[c] = ((dst * (256 - k) + src * k + 128) >> 8) as u8;
                }
            }
        }
    }
}

#[test]
fn spill_matches_scalar_at_clipped_segment_edges() {
    let mut source = Pixmap::new(832, 192).unwrap();
    for (i, px) in source.data_mut().chunks_exact_mut(4).enumerate() {
        let a = i as u8;
        px.copy_from_slice(&[a / 2, a, a / 3, a]);
    }
    for ((x, y, w, h), light) in [
        ((17, 20, 1500, 122), [67, 171, 225, 120]),
        ((-85, -23, 1550, 311), [255, 101, 0, 255]),
        ((23, 13, 805, 163), [248, 128, 88, 74]),
        ((4, 77, 769, 200), [94, 183, 221, 1]),
        ((688, 148, 140, 49), [240, 65, 10, 0]),
    ] {
        let mut expected = source.clone();
        let mut actual = source.clone();
        spill(&mut actual.as_mut(), (x, y, w, h), light);
        let reach = w.min(h * 5);
        for j in y.max(0)..(y + h).min(192) {
            let v = ((j - y) as f32 + 0.5) / h as f32;
            let rim = (1. - v.min(1. - v) * 6.).max(0.);
            let power = light[3] as f32 * (0.35 + 0.24*v + 0.95*rim*rim);
            for i in x.max(0)..(x + reach).min(832) {
                let t = (i - x) as f32 / reach as f32;
                let k = ((power * (1. - t) * (1. - t)) as u32).min(256);
                let p = &mut expected.data_mut()[((j * 832 + i) * 4) as usize..][..4];
                for c in 0..3 {
                    let tint = light[2-c] as u32 * p[3] as u32 / 255;
                    p[c] = ((p[c] as u32 * (256-k) + tint*k + 128) >> 8) as u8;
                }
            }
        }
        assert!(actual.data() == expected.data(), "spill at ({x}, {y}), {w}x{h}");
    }
}

impl Panels {
    fn invalidate(&mut self, groups: [bool; 2]) {
        if groups[0] || groups[1] {
            self.dirty[0] |= groups[0];
            self.dirty[1] |= groups[1];
            for (layer,changed) in self.resting.iter_mut().zip(groups) {
                if changed {layer.stamp=None;}
            }
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// 歌曲时间、进度和歌词依赖真实媒体时钟，不能因关闭波形动效而冻结。
    pub(super) fn refresh_progress(&mut self) {
        if self.inside {
            self.invalidate([true,false]);
        }
    }

    pub fn ambient(&self)->[u8;4] {
        let m=&self.motion;
        if m.ambient<=0. {return [0;4];}
        let t=m.tint*m.tint*(3.-2.*m.tint);
        let [r,g,b]=std::array::from_fn(|i|
            (self.accent[i] as f32*(1.-t)+self.old_accent[i] as f32*t).round() as u8);
        [r,g,b,((88.+32.*m.play)*m.ambient) as u8]
    }
    pub fn edge_light(&self)->[f32;2] {self.edge}
    pub fn proximity(&mut self,layout:Option<Layout>,x:f64,y:f64) {
        let mut next=[0.;2];
        if let Some(l)=layout {
            for (i,cx) in [l.free-8.,l.right].into_iter().enumerate() {
                let dist=((x-cx)/128.).hypot((y-l.cy)/(l.height*1.22));
                let t=(1.-dist).clamp(0.,1.) as f32;
                next[i]=t*t*(3.-2.*t);
            }
        }
        self.target_edge=next;
    }
    pub fn lift(&self)->f32 {self.motion.lift}

    /// 悬停触发独立于持续动画帧率，低帧率时也在约定时刻开始展开。
    pub(super) fn remaining_dwell(&self) -> Option<std::time::Duration> {
        (self.inside && self.media.is_some() && self.motion.dwell < 0.36)
            .then(|| std::time::Duration::from_secs_f32(0.36 - self.motion.dwell))
    }
    pub fn skip(&mut self,b:Button) {
        if matches!(b,Previous|Next) {
            self.pending_skip=Some((std::time::Instant::now(),if b==Previous {-1.}else{1.}));
        }
    }
    pub fn update_status(&mut self)->bool {
        let t=unsafe{windows::Win32::System::SystemInformation::GetLocalTime()};
        let now=(t.wMonth,t.wDay,t.wHour,t.wMinute,crate::menubar::power(),crate::menubar::dock_net());
        if self.status==Some(now){return false}
        self.status=Some(now);self.status_ink=None;self.invalidate([false,true]);true
    }

    pub fn resize(&mut self,target:[bool;4],dt:f32,reduce:bool)->bool{
        let Some(widths)=self.widths.as_mut()else{return false};
        let mut changed=false;
        for (x,on) in widths.iter_mut().zip(target){changed|=approach(x,on,if reduce{0.}else{(-dt*23.).exp()});}
        if changed{self.invalidate([false,true])}else{self.widths=None}
        changed
    }
    pub fn wing(&self)->f32 {self.motion.wing}
    pub fn point(&mut self,p:Option<(usize,f32,f32)>) {
        if self.pointer!=p {
            let affected = |i| self.pointer.is_some_and(|v|v.0==i) || p.is_some_and(|v|v.0==i);
            self.invalidate([affected(0),affected(1)]);
            self.pointer=p;
        }
    }

    // Finite transitions settle independently of playback cadence.
    pub fn advance(&mut self,dt:f32,hover:Option<Button>,press:Option<Button>,reduce:bool)->bool {
        let m=&mut self.motion;
        let playing=self.media.as_ref().is_some_and(|x|x.playing);
        let smooth=if reduce {0.} else {(-dt*18.).exp()};
        let mut player=approach(&mut m.play,playing,smooth);
        let art=self.media.as_ref().is_some_and(|s|s.art.is_some());
        player|=approach(&mut m.ambient,art,if reduce {0.}else{(-dt*7.).exp()});
        if m.tint>0. {
            m.tint=if reduce {0.}else{(m.tint-dt*1.55).max(0.)};
            player=true;
        }
        player|=approach(&mut m.controls,self.inside,smooth);
        let inside=self.inside && self.media.is_some();
        m.dwell=if inside {(m.dwell+dt).min(0.36)}else{0.};
        let waiting=inside && m.dwell<0.36;
        let target=if inside && (reduce || m.dwell>=0.36) {1.}else{0.};
        if m.lift!=target || m.speed!=0. {
            let delta=m.lift-target;
            let j=m.speed+23.*delta;
            let decay=(-23.*dt).exp();
            m.lift=target+(delta+j*dt)*decay;
            m.speed=(m.speed-23.*j*dt)*decay;
            if reduce || ((m.lift-target).abs()<0.002 && m.speed.abs()<0.05) {
                m.lift=target;
                m.speed=0.;
            }
            player=true;
        }
        // Analytic damped spring: preserve velocity through direction reversals.
        let mut actions=false;
        let goal=if self.pointer.is_some_and(|p|p.0==1) {1.}else{0.};
        if m.wing!=goal || m.velocity!=0. {
            let delta=m.wing-goal;
            let (s,c)=(dt*16.).sin_cos();
            let decay=(-dt*20.).exp();
            m.wing=goal+decay*(delta*c+(m.velocity+20.*delta)*s/16.);
            m.velocity=decay*(m.velocity*c-(20.*m.velocity+656.*delta)*s/16.);
            if reduce || ((m.wing-goal).abs()<0.002 && m.velocity.abs()<0.05) {
                m.wing=goal;
                m.velocity=0.;
            }
            actions=true;
        }
        let prev=m.hold;
        m.hold=if hover==Some(Lock) && press==Some(Lock) {
            if reduce {1.}else{(prev+dt*1.65).min(1.)}
        }else{0.};
        actions|=m.hold!=prev;
        if m.love>0. {m.love=if reduce {0.}else{(m.love-dt*2.3).max(0.)};player=true;}
        let mut changed=[player,actions];
        for (i,(x,y,alpha)) in self.lights.iter_mut().enumerate() {
            let target=self.pointer.filter(|p|p.0==i);
            if let Some((_,tx,ty))=target {
                for (val,to) in [(x,tx),(y,ty)] {
                    if *val!=to {
                        *val=if *alpha==0. || (*val-to).abs()<0.08 {to}else{to+(*val-to)*smooth*smooth};
                        changed[i]=true;
                    }
                }
            }
            changed[i]|=approach(alpha,target.is_some(),if target.is_none() && !reduce {(-dt*10.).exp()}else{smooth});
        }
        for (i,(v,goal)) in self.edge.iter_mut().zip(self.target_edge).enumerate() {
            if *v!=goal {
                *v=if reduce || (*v-goal).abs()<0.005 {goal}else{goal+(*v-goal)*smooth};
                changed[i]=true;
            }
        }
        for i in 0..8 {
            let hot=hover.is_some_and(|b|b as usize==i);

            let group=usize::from(i>=Desktop as usize && i!=Heart as usize);
            changed[group]|=approach(&mut m.hot[i],hot,smooth);
            changed[group]|=approach(&mut m.press[i],hot && press==hover,smooth*smooth);
        }
        if m.reveal>0. {
            let d=if reduce {2.}else{dt};
            m.reveal=(m.reveal-d*2.8).max(0.);

            changed[0]=true;
        }
        if m.reveal==0. {self.previous=None;self.outgoing=None;}
        self.invalidate(changed);
        (changed[0] || changed[1] || waiting) && !reduce
    }

    pub fn sync(&mut self, hwnd:windows::Win32::Foundation::HWND, want:bool) {
        if self.listening!=want {
            crate::widget_data::dock_listen(hwnd,want);
            self.listening=want;
            if !want {self.track=0;self.media=None;self.clear();}
        }
        if want {
            let last=self.track;
            if !crate::widget_data::song_changed(last) {return}
            let liked=self.media.as_ref().and_then(|s|s.liked);
            let old_art=self.media.as_ref().and_then(|s|s.art.clone());
            let old=self.media.clone();
            crate::widget_data::dock_song(&mut self.track,&mut self.media);
            if last!=self.track {
                if old.as_ref().zip(self.media.as_ref()).is_some_and(|(a,b)|a.source!=b.source || a.title!=b.title || a.artist!=b.artist) {
                    self.motion.direction=self.pending_skip.take()
                        .filter(|(t,_)|t.elapsed().as_secs_f32()<2.).map_or(1.,|v|v.1);
                    self.outgoing=self.caption.take();
                    self.motion.reveal=1.;
                    self.previous=old_art.clone();
                }
                let art=self.media.as_ref().and_then(|s|s.art.as_ref());
                if liked==Some(false) && self.media.as_ref().is_some_and(|s|s.liked==Some(true))
                    && old.as_ref().zip(self.media.as_ref()).is_some_and(|(a,b)|a.source==b.source && a.title==b.title && a.artist==b.artist) {
                    self.motion.love=1.;
                }
                if art.is_some() && old_art.as_ref().map(std::sync::Arc::as_ptr)!=art.map(std::sync::Arc::as_ptr) {
                    let next=palette(art.map(|a|a.as_ref()));
                    let [r,g,b,_]=self.ambient();
                    self.old_accent=if self.motion.ambient>0. {[r,g,b]}else{next};
                    self.accent=next;
                    self.motion.tint=1.;
                    self.previous=old_art;
                    self.motion.reveal=1.;
                }

            }
        }
    }

    pub fn ready(&self)->bool { self.motion.controls>0.48 }

    pub fn clear(&mut self) {
        self.caption_key=None;self.mini=None;self.layers=[None,None];self.status_ink=None;
        self.caption=None;self.outgoing=None;self.previous=None;self.detail=None;
        self.cover_cache=CoverCache::default();
        self.release_resting();
    }

    pub(super) fn release_resting(&mut self) {
        self.resting=Default::default();
    }

    pub fn draw(&mut self, layout:Layout, pm:&mut PixmapMut, base:Transform, dpi:f32,
                scene:Option<(&Pixmap,f32,f32)>, generation:u64,tint:Tint) {
        let previous=self.layers.each_ref().map(|v|v.as_ref().map(|v|v.0));
        self.prepare(layout,base,dpi,scene,generation,tint);
        let mut redraw=[true;2];
        let mut save=[None;2];
        for (i,layer) in self.layers.iter().enumerate() {
            let Some((key,_,_,_))=layer else{continue;};
            // 展开和收起时持续更新真实时间、进度与歌词，不缓存动态内容。
            if previous[i]!=Some(*key) || self.dirty[i] || (i==0 && (self.inside || layout.rise>0.)) {continue;}
            let Some(rect)=key.dirty_rect(i==0,pm.width(),pm.height()) else{continue;};
            if !RestingGroup::can_reuse(pm,rect) {continue;}
            let frame=GroupFrame{glass:*key,bounds:rect,beat:if i==0 {self.beat} else {0}};
            if self.resting[i].restore(pm,frame) {
                redraw[i]=false;
            } else {
                save[i]=Some(frame);
            }
        }
        self.composite_groups(layout,pm,dpi,redraw);
        for (i,entry) in save.into_iter().enumerate() {
            if let Some(frame)=entry {
                self.resting[i].capture(pm,frame);
            }
        }
        self.dirty=[false;2];
        self.painted_beat=self.beat;
    }

    fn prepare(&mut self,layout:Layout,base:Transform,dpi:f32,scene:Option<(&Pixmap,f32,f32)>,generation:u64,tint:Tint) {
        let h=layout.height as f32;
        for (idx,(start,_)) in layout.groups().into_iter().enumerate() {
            if idx==0 && layout.solo {self.layers[0]=None;continue;}
            let pitch=layout.spacing(idx) as f32;
            let extra=if idx==0 {layout.extra as f32}else{0.};
            let offset=if idx==0 {layout.transport() as f32}else{0.};
            let rise=if idx==0 {layout.rise as f32}else{0.};
            let mut at=Point::from_xy(start as f32-offset,layout.cy as f32-h*0.5-rise);
            let h=h+rise;
            base.map_point(&mut at);
            let w=layout.width(idx) as f32;
            if w<1. {self.layers[idx]=None;continue;}
            let key=Key{x:at.x.round() as i32,y:at.y.round() as i32,w:(w*dpi).round() as u32,
                h:(h*dpi).round() as u32,dpi:dpi.to_bits(),extra:extra.to_bits(),scene:generation,
                scene_origin:scene.map(|(_,x,y)|(x.to_bits(),y.to_bits())),
                track:if idx==0 {self.track}else{0},tint};
            if self.layers[idx].as_ref().is_none_or(|(old,_,_,_)| *old!=key) {
                self.layers[idx]=None;
                let radius=(h*0.48).min(30.);
                let mut panel=scene.and_then(|(bg,ox,oy)| {
                    gfx::dock_glass(bg,0.,0.,key.w as f32,key.h as f32,radius*dpi,gfx::dock_band(h)*dpi,
                        (at.x.round()+ox,at.y.round()+oy),(0.,0.)).map(|(p,_,_)|p)
                });
                let tf=Transform::from_scale(dpi,dpi);
                let Some(shape)=gfx::rrect(0.,0.,w,h,radius) else{continue};
                let mut ink=Paint{anti_alias:true,..Default::default()};
                if panel.is_none() {
                    panel=Pixmap::new(key.w,key.h);
                    if let Some(p)=panel.as_mut(){
                        ink.set_color(Color::from_rgba8(60,48,36,165));
                        p.fill_path(&shape,&ink,FillRule::Winding,tf,None);
                    }
                }
                let Some(mut p)=panel else{continue};
                gfx::finish_dock(&mut p,0.,key.h as f32);
                if scene.is_some() {transmit(&mut p);}
                if let Some((r,g,b,a))=tint {
                    ink.set_color(Color::from_rgba8(b,g,r,a));
                    p.fill_path(&shape,&ink,FillRule::Winding,tf,None);
                }

                gfx::plate_edge(&mut p.as_mut(),tf,(0.,0.,w,h),radius,dpi,0.31);
                // A narrow secondary caustic inside the lower rim.
                gfx::glass_light(&mut p.as_mut(),tf,(2.,2.,w-4.,h-4.),radius-2.,
                    (w*0.72,h),h*1.35,(203,232,255,6),41);
                let dark=|pos:f32|super::dot_dark_on(p.data(),key.w as i32,key.h as i32,
                    (pos*dpi) as i32,(h*0.5*dpi) as i32,(8.*dpi) as i32,false).unwrap_or(false);
                let label_dark=dark(w*0.5);
                let colors:[bool;4]=std::array::from_fn(|i|dark(offset+6.+(i as f32+0.5)*pitch));
                if idx==0 {
                    let h=layout.height as f32;
                    let tag=(key.track,key.w,key.dpi,h.to_bits(),label_dark);
                    // 没有封面时音符烘在玻璃上，标题和歌手仍可跨高度复用。
                    if extra>0. && self.media.as_ref().is_some_and(|m|m.art.is_none()) {
                        music_placeholder(&mut p,h,dpi);
                    }
                    if self.caption_key!=Some(tag) {
                        self.caption_key=Some(tag);
                        self.detail=None;
                        self.caption=self.media.as_ref().filter(|_|extra>0.).and_then(|song|{
                            let mut text=Pixmap::new(key.w,(h*dpi).round() as u32)?;
                            metadata(&mut text,song,w-if crate::widget_data::netease(&song.source){h*0.84}else{12.},h,dpi,label_dark);
                            Some(text)
                        });
                    }
                }
                self.layers[idx]=Some((key,p,colors,label_dark));
            }
        }
    }

    pub fn refresh_controls(&mut self,layout:Layout,surface:&mut gfx::Surface,
                            hwnd:windows::Win32::Foundation::HWND,dpi:f32,
                            scene:Option<(&Pixmap,f32,f32)>,generation:u64,tint:Tint)->bool {
        let Some(dirty)=self.repaint_groups(layout,surface,dpi,scene,generation,tint) else{return false};
        dirty.into_iter().flatten().all(|r|surface.present_dirty(hwnd,r))
    }

    /// 两侧面板的底图与内容独立更新。先检查全部新旧边界，场景失效或越界时回退整窗绘制。
    fn repaint_groups(&mut self, layout:Layout, surface:&mut gfx::Surface, dpi:f32,
                      scene:Option<(&Pixmap,f32,f32)>, generation:u64, tint:Tint) -> Option<[Option<RECT>;2]> {
        let previous=self.layers.each_ref().map(|layer|layer.as_ref().map(|v|v.0));
        let origin=scene.map(|(_,x,y)|(x.to_bits(),y.to_bits()));
        if previous==[None,None] || previous.iter().flatten().any(|key|
            key.dpi!=dpi.to_bits() || key.scene!=generation || key.scene_origin!=origin || key.tint!=tint
        ) {return None;}

        self.prepare(layout,Transform::from_scale(dpi,dpi),dpi,scene,generation,tint);
        let mut changed=self.dirty;
        changed[0]|=self.painted_beat!=self.beat;
        let mut dirty=[None;2];
        for (i,layer) in self.layers.iter().enumerate() {
            let next=layer.as_ref().map(|v|v.0);
            if next.is_none() && !(i==0 && layout.solo) && layout.width(i)>=1. {return None;}
            changed[i]|=previous[i]!=next;
            if !changed[i] {continue;}
            // 收起播放器或快捷按钮时原来的像素也要清除，两个面板之间的 Dock 不动。
            for key in [previous[i],next].into_iter().flatten() {
                let rect=key.dirty_rect(i==0,surface.w,surface.h)?;
                dirty[i]=Some(dirty[i].map_or(rect,|old:RECT| RECT {
                    left:old.left.min(rect.left), top:old.top.min(rect.top),
                    right:old.right.max(rect.right), bottom:old.bottom.max(rect.bottom),
                }));
            }
        }
        let stride=surface.w as usize*4;
        let bytes=surface.bytes();
        for rect in dirty.iter().flatten() {
            for row in control_rows(bytes,stride,*rect) {row.fill(0);}
        }
        self.composite_groups(layout,&mut surface.pixmap(),dpi,changed);
        self.dirty=[false;2];
        self.painted_beat=self.beat;
        Some(dirty)
    }

    #[cfg(test)]
    fn composite(&mut self,layout:Layout,pm:&mut PixmapMut,dpi:f32,count:usize){
        self.composite_groups(layout,pm,dpi,[count>0,count>1]);
    }

    fn composite_groups(&mut self,layout:Layout,pm:&mut PixmapMut,dpi:f32,changed:[bool;2]){
        let h=layout.height as f32;
        for (idx,(_,buttons)) in layout.groups().into_iter().enumerate() {
            if !changed[idx] {continue;}
            if idx==0 && layout.solo {continue;}
            let pitch=layout.spacing(idx) as f32;
            let extra=if idx==0 {layout.extra as f32}else{0.};
            let offset=if idx==0 {layout.transport() as f32}else{0.};
            let Some((k,p,colors,label_dark))=&self.layers[idx] else{continue};

            gfx::blit_over(pm,p,k.x,k.y);
            let tf=Transform::from_row(dpi,0.,0.,dpi,k.x as f32,k.y as f32);
            let mut ink=Paint{anti_alias:true,..Default::default()};
            let m=&self.motion;
            let w=k.w as f32/dpi;
            let rise=if idx==0 {layout.rise as f32}else{0.};
            let open=(rise/58.).min(1.);
            let rect=(0.8,0.8,w-1.6,h+rise-1.6);
            let radius=(h*0.48).min(30.)-0.8;
            let pull=self.edge[idx];

            let (x,y,intensity)=self.lights[idx];
            if intensity>0. {
                let (ox,oy)=(k.x as f32,k.y as f32);
                gfx::moving_lens(pm,p,(k.x,k.y),(ox+x*dpi,oy+y*dpi),
                    (ox,oy,k.w as f32,k.h as f32),dpi,intensity*0.45);
                gfx::glass_light(pm,tf,rect,radius,(x,y),88.,(213,235,255,(24.*intensity) as u8),(118.*intensity) as u8);
            }
            if pull>0. {
                let x=if idx==0 {w-1.}else{1.};
                gfx::glass_light(pm,tf,rect,radius,(x,h*0.44),h*1.64,(186,227,255,(46.*pull) as u8),(145.*pull) as u8);
            }
            if extra>0. && m.ambient>0. {
                let [r,g,b,amount]=self.ambient();
                let pulse=if layout.wave_visible() && self.beat>0 {
                    (self.beat as f32*0.092).sin()*m.play
                }else{0.};
                let a=amount as f32;
                gfx::glass_light(pm,tf,rect,radius,(h*0.63+8.*pulse,h*0.84),
                    h*3.20,(r,g,b,(a*(1.42+0.12*pulse)) as u8),amount);
                gfx::glass_light(pm,tf,rect,radius,(w-h*0.22,h*0.92),
                    h*3.75,(r,g,b,(a*0.72) as u8),amount);
            }
            shoulder(pm,(k.x,k.y,k.w as i32,k.h as i32),idx==0,pull,radius*dpi+0.8*dpi);
            // Keep clock and symbols out of the texture sampled by the moving lens.
            if idx==1 && layout.status>0. {
                let compact=layout.compact_status();
                let tag=(k.dpi,k.h,compact,*label_dark);
                if self.status_ink.as_ref().is_none_or(|v|v.0!=tag) {
                    self.status_ink=self.status.and_then(|(month,day,hour,min,bat,net)|{
                        let mut ink=Pixmap::new(((if compact{64.}else{214.})*dpi).ceil() as u32,k.h)?;
                        draw_status(&mut ink,dpi,h,*label_dark,compact,(month,day,hour,min),bat,net);
                        Some((tag,ink))
                    });
                }
                if let Some((_,ink))=&self.status_ink {gfx::blit_over(pm,ink,k.x,k.y);}
            }
            if extra>0. {
                if let Some(song)=&self.media {
                    let glow=m.controls;
                    let has_heart=crate::widget_data::netease(&song.source);
                    let visible=(1.-glow*1.35).max(0.)*(1.-open);
                    let dir=if m.direction<0. {-1.}else{1.};
                    let fade=self.outgoing.as_ref().filter(|old|old.width()==k.w && old.height()==(h*dpi).round() as u32)
                        .map_or(0.,|_|m.reveal*m.reveal*(3.-2.*m.reveal));
                    if let Some(text)=self.outgoing.as_ref().filter(|_|fade*visible>0.) {
                    draw_text_layer(pm,text,k.x-(dir*10.*dpi*(1.-fade)) as i32,
                        k.y-(glow*13.*dpi).round() as i32,visible*fade);
                    }
                    if let Some(text)=self.caption.as_ref().filter(|_|visible>0.) {
                    draw_text_layer(pm,text,k.x+(dir*10.*dpi*fade) as i32,
                        k.y-(glow*13.*dpi).round() as i32,visible*(1.-fade));
                    }
                    if glow>0.08 && h>=43. && open<1. {
                        let progress=crate::widget_data::dock_progress(song);
                        let line=progress.as_ref().map_or(0,|v|v.2);
                        let reveal=((glow-0.08)/0.92).clamp(0.,1.)*(1.-open);
                        let x=h+6.;
                        let width=w-x-if has_heart{h*0.86}else{16.};
                        if self.detail.as_ref().is_none_or(|v|v.0!=line) {
                            let text=progress.as_ref().and_then(|v|v.1.get(line.checked_sub(1)?))
                                .map(|v|v.1.as_str()).filter(|s|!s.is_empty()).unwrap_or(&song.title);
                            if let Some(mut p)=Pixmap::new(k.w,k.h) {
                                label(&mut p,text,x*dpi,width*dpi,h*0.225*dpi,11.5*dpi,600,*label_dark,true);
                                self.detail=Some((line,p));
                            }
                        }
                        if let Some((_,p))=&self.detail {
                            draw_text_layer(pm,p,k.x,k.y,reveal);
                        }
                        if let Some((pos,_,_))=progress {
                            let c=if *label_dark {16}else{255};
                            for (n,alpha) in [(1.,48.),(pos,228.)] {
                                if let Some(bar)=gfx::rrect(x,h-7.,(width*n).max(2.),2.4,1.2) {
                                    ink.set_color(Color::from_rgba8(c,c,c,(alpha*reveal) as u8));
                                    pm.fill_path(&bar,&ink,FillRule::Winding,tf,None);
                                }
                            }
                        }
                    }
                    let (x,size)=art_box(h,m.play,glow);
                    let (header,timeline)=layout.player_header();
                    let side=size+((58.+3.*m.play)*header-size)*open;
                    let art_x=x+(46.-x)*open-2.*glow*(1.-open);
                    let center=h*0.5+(44.*header-h*0.5)*open;
                    let r=m.reveal;
                    let mix=r*r*(3.-2.*r);
                    if rise>0. {
                        let (pos,end)=crate::widget_data::dock_times(song).unwrap_or_default();
                        let key=(self.track,k.w,k.dpi,*label_dark,pos/1000,end/1000,header.to_bits());
                        if self.mini.as_ref().is_none_or(|v|v.0!=key) {
                            if let Some(mut text)=Pixmap::new(k.w,(84.*dpi).ceil() as u32) {
                                let x=if song.art.is_some(){89.}else{h+6.};
                                let width=w-x-16.;
                                let dark=*label_dark;
                                let dy=dpi*header;
                                label(&mut text,&song.title,x*dpi,width*dpi,30.*dy,15.*dy,650,dark,false);
                                label(&mut text,&song.artist,x*dpi,width*dpi,51.*dy,12.*dy,400,dark,false);
                                if end>0 {
                                    let time=|t:u64|format!("{}:{:02}",t/60000,t/1000%60);
                                    label(&mut text,&format!("{}   /   {}",time(pos),time(end)),x*dpi,width*dpi,69.*dy,10.*dy,500,dark,false);
                                }
                                self.mini=Some((key,text));
                            }
                        }
                        if let Some((_,text))=&self.mini {
                            let t=(1.-r*1.16).clamp(0.,1.);
                            draw_text_layer(pm,text,k.x+(dir*12.*dpi*(1.-t)) as i32,k.y,t*open*open);
                        }
                        if end==0 && rise+h>113. {
                            // Playback indicator only. Never invent duration or position.
                            let c=if *label_dark {20}else{255};
                            let alpha=((rise+h-113.)/16.).clamp(0.,1.);
                            ink.set_color(Color::from_rgba8(c,c,c,(alpha*149.) as u8));
                            let phase=(self.beat%10000) as f32*0.29;
                            for i in 0..9 {
                                let a=i as f32-4.;
                                let v=(phase+a*1.2).sin()*0.5+0.5;
                                let len=2.+m.play*(2.+v*12.)*(1.-a.abs()*0.15);
                                if let Some(bar)=gfx::rrect(44.+a*4.,rise+h*0.5-len*0.5,2.3,len,1.15) {
                                    pm.fill_path(&bar,&ink,FillRule::Winding,tf,None);
                                }
                            }
                        }
                        if let Some((bar_y,opacity))=timeline.filter(|_|end>0) {
                            let c=if *label_dark {20}else{255};
                            for (n,a) in [(1.,60.),(pos as f32/end as f32,224.)] {
                                if let Some(bar)=gfx::rrect(19.,bar_y,((w-38.)*n).max(2.),3.,1.5) {
                                    ink.set_color(Color::from_rgba8(c,c,c,(a*opacity) as u8));
                                    pm.fill_path(&bar,&ink,FillRule::Winding,tf,None);
                                }
                            }
                        }
                    }
                    if let Some(old)=&self.previous {
                        cover(pm,tf.pre_translate(art_x-dir*side*0.22*(1.-mix),center).pre_rotate(-dir*9.*(1.-mix)),old,side*(0.66+0.34*mix),mix,None);
                    }
                    if let Some(art)=&song.art {
                        let bounce=(r*std::f32::consts::TAU).sin()*0.034;
                        let stable=r==0. && (m.play==1. || m.play==0.) && (glow==0. || glow==1.)
                            && (rise==0. || layout.lift(1.).rise==layout.rise);
                        let cache=if stable {self.cover_cache.for_art(art)} else {None};
                        cover(pm,tf.pre_translate(art_x+dir*side*0.24*mix,center).pre_rotate(dir*8.*mix),art,side*(1.-0.29*mix+bounce),1.-mix,cache);
                    }
                    let center=h*0.5+rise;
                    if has_heart {
                        let hot=m.hot[Heart as usize];
                        let press=m.press[Heart as usize];
                        let badge=1.-glow;
                        let heart_x=w-h*0.46;
                        let at=tf.pre_translate(heart_x,center-1.6*hot);
                        if let Some(path)=PathBuilder::from_circle(0.,0.,h*(0.255+0.024*hot)) {
                            let shade=if *label_dark {255}else{0};
                            ink.set_color(Color::from_rgba8(shade,shade,shade,(31.+36.*hot) as u8));
                            pm.fill_path(&path,&ink,FillRule::Winding,at,None);
                        }
                        if m.love>0. {
                            let pop=(m.love*std::f32::consts::PI).sin();
                            if let Some(ring)=PathBuilder::from_circle(0.,0.,h*(0.13+0.25*(1.-m.love))) {
                                ink.set_color(Color::from_rgba8(133,93,255,(174.*pop*m.love) as u8));
                                pm.stroke_path(&ring,&ink,&Stroke{width:1.5,..Default::default()},at,None);
                            }
                            gfx::glass_light(pm,tf,rect,radius,(heart_x,center),side*0.85,(255,42,91,(100.*pop) as u8),70);
                        }
                        let z=(h/61.)*(0.76+0.08*glow)*(1.+0.10*hot-0.19*press+0.30*(m.love*std::f32::consts::PI).sin());
                        let mut p=PathBuilder::new();
                        p.move_to(0.,9.);
                        p.cubic_to(-3.,6.,-10.,2.,-10.,-3.);
                        p.cubic_to(-10.,-9.,-3.,-11.,0.,-6.);
                        p.cubic_to(3.,-11.,10.,-9.,10.,-3.);
                        p.cubic_to(10.,2.,3.,6.,0.,9.);
                        p.close();
                        if let Some(path)=p.finish(){
                            let tf=at.pre_scale(z,z);
                            if song.liked==Some(true) {
                                ink.set_color(Color::from_rgba8(83,48,255,255));
                                let fill=((1.-m.love)*4.).min(1.);
                                pm.fill_path(&path,&ink,FillRule::Winding,tf.pre_scale(fill,fill),None);
                            }
                            ink.set_color(match song.liked {
                                Some(true)=>Color::from_rgba8(97,70,255,255),
                                Some(false) if *label_dark=>Color::from_rgba8(37,29,23,242),
                                Some(false)=>Color::from_rgba8(255,255,255,250),
                                None=>Color::from_rgba8(220,220,220,142),
                            });
                            pm.stroke_path(&path,&ink,&Stroke{width:1.85+badge*0.65,..Default::default()},tf,None);
                        }
                    }
                    if m.play>0. && layout.wave_visible() && visible>0. {
                        let at=tf.pre_translate(h+5.,h*0.68-glow*13.);
                        let v=if *label_dark {20}else{255};
                        ink.set_color(Color::from_rgba8(v,v,v,(218.*visible*m.play) as u8));
                        for i in 0..5 {
                            let phase=(self.beat%1_000_000) as f32*0.0625;
                            let x=i as f32;
                            let env=1.-0.19*(x-2.).abs();
                            let wave=(phase*(8.+x*0.87)+x*1.37).sin()*0.34
                                +(phase*5.1-x*0.89).cos()*0.16+0.5;
                            let swell=0.84+0.16*(phase*2.8-x*0.32).cos();
                            let len=2.+env*(3.+wave*13.)*m.play*swell;
                            if let Some(bar)=gfx::rrect(x*3.25,-len*0.5,2.,len,1.) {
                                pm.fill_path(&bar,&ink,FillRule::Winding,at,None);
                            }
                        }
                    }
                }
            }
            let show=if extra>0. {((m.controls-0.26)/0.74).max(0.)}else{1.};
            if show==0. {continue;}
            for (j,&b) in buttons.iter().enumerate() {
                let show=if idx==1 {
                    layout.spaces()[j]
                }else if extra>0. {
                    let lag=j as f32*0.1;
                    ((show-lag)/(1.-lag)).max(0.)
                }else{show};
                if show<=0. {continue;}
                if idx==0 && self.media.as_ref().is_some_and(|s|!s.can(j as u8)){continue;}
                let hot=m.hot[b as usize];
                let down=m.press[b as usize];
                let cx=offset+6.+(j as f32+0.5)*pitch;
                let cy=rise+if extra>0. && h>=43. {h*(0.60-0.10*open)}else{h*0.5};
                let cx=if idx==1 {layout.status as f32+6.+pitch*(layout.spaces()[..j].iter().sum::<f32>()+show*0.5)}else{cx};
                let local=tf.pre_translate(cx,cy-1.7*hot+2.*down+4.*(1.-show));
                let v=if colors[j]{23}else{255};
                if b==Lock && m.hold>0. {
                    let mut arc=PathBuilder::new();
                    for n in 0..=32 {
                        let a=std::f32::consts::TAU*(n as f32/32.*m.hold-0.25);
                        let (x,y)=(a.cos()*pitch*0.39,a.sin()*pitch*0.39);
                        if n==0 {arc.move_to(x,y);}else{arc.line_to(x,y);}
                    }
                    if let Some(path)=arc.finish() {
                        ink.set_color(Color::from_rgba8(v,v,v,192));
                        pm.stroke_path(&path,&ink,&Stroke{width:1.5,line_cap:tiny_skia::LineCap::Round,..Default::default()},local,None);
                    }
                }
                let alpha=if extra>0. && h>=46. {0.}else{22.*hot*show};
                if alpha>0. {
                    if let Some(circle)=PathBuilder::from_circle(0.,0.,(pitch-6.)*(0.5+0.06*hot-0.08*down)) {
                        ink.set_color(Color::from_rgba8(v,v,v,((alpha+36.*down)*show) as u8));
                        pm.fill_path(&circle,&ink,FillRule::Winding,local,None);
                    }
                }
                if b==PlayPause && extra>0. && h>=46. {
                    let rad=h*0.262;
                    if let Some(circle)=PathBuilder::from_circle(0.,0.,rad) {
                        ink.set_color(Color::from_rgba8(255,255,255,((64.+46.*hot)*show) as u8));
                        pm.fill_path(&circle,&ink,FillRule::Winding,local,None);
                        ink.set_color(Color::from_rgba8(255,255,255,(110.*show) as u8));
                        pm.stroke_path(&circle,&ink,&Stroke{width:0.7,..Default::default()},local,None);
                    }
                }
                let s=pitch/44.*(if b==PlayPause {1.04}else{0.92})*(1.+0.14*hot-0.20*down)
                    *if idx==1 {show}else if extra>0. && h>=46. {(h/65.).min(1.)}else{1.};
                ink.set_color(Color::from_rgba8(v,v,v,(246.*show) as u8));
                if b==PlayPause {
                    let t=m.play;
                    for (x0,x1,y0,y1) in [(-5.8,-1.6*t,7.5,4.+3.5*t),(1.6*t,7.-1.2*t,4.+3.5*t,0.3+7.2*t)] {
                        let mut bar=PathBuilder::new();
                        bar.move_to(x0,-y0);
                        bar.line_to(x1,-y1);
                        bar.line_to(x1,y1);
                        bar.line_to(x0,y0);
                        bar.close();
                        if let Some(path)=bar.finish() {
                            let at=local.pre_scale(s,s);
                            pm.fill_path(&path,&ink,FillRule::Winding,at,None);
                            pm.stroke_path(&path,&ink,&Stroke{width:0.95,line_join:tiny_skia::LineJoin::Round,..Default::default()},at,None);
                        }
                    }
                }else{
                    let shift=match b {Previous=> -2.2,Next=>2.2,_=>0.}*hot;
                    glyph(pm,local.pre_translate(shift,0.).pre_scale(s,s),b,&ink,hot);
                }
            }
        }
    }
}

// Leave the capsule's curved end clear, including both crossfade frames.
pub(super) const MENU_SEGMENT:usize=6;

fn draw_status(p:&mut Pixmap,d:f32,h:f32,dark:bool,compact:bool,time:(u16,u16,u16,u16),bat:Option<(u8,bool,bool)>,net:Option<crate::menubar::Net>){
    use crate::menubar::{self,Net};
    let (mo,day,hr,min)=time;
    let mid=h*0.5*d;
    let mut strokes=PathBuilder::new();
    for offset in [-4.,0.,4.]{
        strokes.move_to(10.*d,mid+offset*d);
        strokes.line_to(20.*d,mid+offset*d);
    }
    let mut ink=Paint::default();
    let color=if dark{18}else{255};
    ink.set_color_rgba8(color,color,color,245);
    if let Some(path)=strokes.finish(){
        p.stroke_path(&path,&ink,&Stroke{width:1.55*d,line_cap:tiny_skia::LineCap::Round,..Default::default()},Transform::identity(),None);
    }
    label(p,&format!("{hr:02}:{min:02}"),24.*d,40.*d,mid-6.*d,12.5*d,600,dark,true);
    label(p,&format!("{mo:02}/{day:02}"),24.*d,40.*d,mid+7.*d,10.*d,430,dark,true);
    if compact{return}
    let Some(mut layer)=Pixmap::new((214.*d).ceil() as u32,p.height())else{return};
    let tf=Transform::from_scale(d,d);
    let cy=h*0.5;
    let mut paint=Paint::default();paint.set_color_rgba8(255,255,255,240);
    let mut b=PathBuilder::new();
    b.move_to(73.,cy+4.);b.line_to(85.,cy+4.);b.quad_to(84.,cy+2.,84.,cy-1.);
    b.cubic_to(84.,cy-9.,74.,cy-9.,74.,cy-1.);b.quad_to(74.,cy+2.,73.,cy+4.);
    b.move_to(77.,cy+6.);b.quad_to(79.,cy+8.,81.,cy+6.);
    b.move_to(103.,cy+3.);b.line_to(109.,cy-3.);b.line_to(115.,cy+3.);
    if let Some(path)=b.finish(){layer.stroke_path(&path,&paint,&Stroke{width:1.65,line_cap:tiny_skia::LineCap::Round,line_join:tiny_skia::LineJoin::Round,..Default::default()},tf,None);}
    match net{
        Some(Net::Wifi(b))=>menubar::draw_wifi(&mut layer,130.*d,mid-6.*d,18.*d,13.*d,b,false),
        Some(Net::Wired)=>menubar::draw_wired(&mut layer,130.*d,mid,d),
        Some(Net::WifiLimited|Net::WiredLimited)=>menubar::draw_bang(&mut layer,136.*d,mid-6.*d,13.*d),
        _=>menubar::draw_wifi_slashed(&mut layer,130.*d,mid-6.*d,18.*d,13.*d),
    }
    if let Some((pct,ac,ch))=bat{menubar::draw_battery(&mut layer,157.*d,mid-6.*d,24.*d,12.*d,pct,ac,ch);}
    else{label(&mut layer,"AC",157.*d,24.*d,mid,11.*d,600,false,true);}
    menubar::draw_cc(&mut layer,190.*d,mid,d);
    if dark{for px in layer.data_mut().chunks_exact_mut(4){let a=px[3]/10;px[..3].fill(a);}}
    gfx::blit_over(&mut p.as_mut(),&layer,0,0);
}

#[test]
fn status_is_not_refracted(){
    let mut panels=Panels::default();
    panels.update_status();
    for dpi in [1.0f32,1.25,1.5,2.] {
        for free in [360.,100.] {
            let l=Layout::for_dock(960.,40.,58.,free,[1.;4],true).unwrap();
            let mut frame=Pixmap::new((960.*dpi) as u32,(80.*dpi) as u32).unwrap();
            panels.draw(l,&mut frame.as_mut(),Transform::from_scale(dpi,dpi),dpi,None,0,None);
            let ink=panels.status_ink.as_ref().unwrap().1.clone();
            let glass=panels.layers[1].as_ref().unwrap().1.clone();
            let mut plain=Panels::default();
            plain.prepare(l,Transform::from_scale(dpi,dpi),dpi,None,0,None);
            assert_eq!(glass.data(),plain.layers[1].as_ref().unwrap().1.data());
            assert!(ink.data().iter().any(|v|*v!=0));
            panels.lights[1]=(74.,26.,1.);
            frame.fill(Color::TRANSPARENT);
            panels.composite(l,&mut frame.as_mut(),dpi,2);
            assert_eq!(ink.data(),panels.status_ink.as_ref().unwrap().1.data());
        }
    }
}
#[test]
fn system_strip_layout(){
    for (free,compact) in [(96.,true),(240.,true),(360.,false)]{
        let l=Layout::for_dock(1920.,64.,53.,free,[1.;4],true).unwrap().extend(1.);
        assert_eq!(l.compact_status(),compact);
        assert!(l.right+l.width(1)<=1920.);
        assert_eq!(l.hit(l.right+15.,64.),Some(System));
        assert_eq!(l.segment(l.right+15.),MENU_SEGMENT);
        assert_eq!(l.segment(l.right+24.),0);
        assert_eq!(l.hit(l.right+24.,64.),Some(System));
        if !compact {for i in 1..=5{assert_eq!(l.segment(l.right+79.+30.*(i-1) as f64),i);}}
    }
}
#[test]
#[ignore]
fn system_strip_preview(){
    let mut image=Pixmap::new(900,300).unwrap();
    image.fill(Color::from_rgba8(78,53,39,255));
    let mut panels=Panels::default();
    panels.update_status();
    for (n,free) in [410.,220.,96.].into_iter().enumerate(){
        let mut l=Layout::for_dock(750.,34.+66.*n as f64,52.,free,[1.;4],true).unwrap();
        l.right=22.;l.solo=true;
        panels.draw(l,&mut image.as_mut(),Transform::from_scale(1.5,1.5),1.5,None,0,None);
    }
    assert!(gfx::save_png("target/status-preview.png",900,300,image.data()));
    image.fill(Color::from_rgba8(78,53,39,255));
    for (n,x) in [None,Some(72.),Some(111.)].into_iter().enumerate(){
        let mut l=Layout::for_dock(750.,34.+66.*n as f64,52.,410.,[1.;4],true).unwrap();
        l.right=22.;l.solo=true;
        panels.lights[1]=(x.unwrap_or(0.),26.,if x.is_some(){1.}else{0.});
        panels.draw(l,&mut image.as_mut(),Transform::from_scale(1.5,1.5),1.5,None,0,None);
    }
    assert!(gfx::save_png("target/status-hover.png",900,300,image.data()));
}

fn art_box(h:f32,playing:f32,hover:f32)->(f32,f32) {
    (h*0.64,h*(0.68+0.02*playing+0.012*hover))
}

#[test]
fn cover_stays_inside_capsule_during_track_change() {
    for h in [34.,43.,46.,61.,64.] {
        let (x,s)=art_box(h,1.,1.);
        for i in 0..=20 {
            let t=i as f32/20.;
            for (cx,dy,side) in [(x-h*0.07*t,h*0.04*t,s*(1.-0.27*t)),
                                  (x+h*0.07*t,h*0.04*t,s*(1.-0.22*t))] {
                assert!((h*0.5-cx+side*0.5).hypot(dy+side*0.5)<h*0.46);
                assert!(cx+side*0.5<=h);
            }
        }
    }
}

/// 仅在封面完全不透明且停稳时缓存内部像素。圆角、阴影和透明封面仍用本帧的玻璃背景混合。
#[derive(Default)]
struct CoverCache {
    source: std::sync::Weak<Pixmap>,
    opaque: bool,
    interior: Option<CoverInterior>,
}

impl CoverCache {
    fn for_art(&mut self, art:&std::sync::Arc<Pixmap>) -> Option<&mut Option<CoverInterior>> {
        if self.source.as_ptr()!=std::sync::Arc::as_ptr(art) {
            self.source=std::sync::Arc::downgrade(art);
            self.interior=None;
            self.opaque=art.data().chunks_exact(4).all(|p|p[3]==255);
        }
        self.opaque.then_some(&mut self.interior)
    }
}

struct CoverInterior {
    transform: Transform,
    side: f32,
    origin: (i32,i32),
    pixels: Pixmap,
    rim: tiny_skia::Path,
}

impl CoverInterior {
    fn capture(pm:&mut PixmapMut, path:&tiny_skia::Path, transform:Transform, side:f32) -> Option<Self> {
        if transform.kx!=0. || transform.ky!=0. {return None;}
        let shape=path.clone().transform(transform)?;
        let rect=shape.bounds();
        // 圆角半径为短边的 13%。内缩半个半径并留出抗锯齿边缘，内部矩形严格对齐目标像素。
        let pad=rect.width().min(rect.height())*0.065+1.;
        let x=(rect.left()+pad).ceil() as i32;
        let y=(rect.top()+pad).ceil() as i32;
        let right=(rect.right()-pad).floor() as i32;
        let bottom=(rect.bottom()-pad).floor() as i32;
        let (w,h)=(right-x,bottom-y);
        if x<0 || y<0 || right>pm.width() as i32 || bottom>pm.height() as i32 ||
            !(8..=256).contains(&w) || !(8..=256).contains(&h) {return None;}
        let mut outline=PathBuilder::new();
        outline.push_path(&shape);
        outline.push_rect(tiny_skia::Rect::from_xywh(x as f32,y as f32,w as f32,h as f32)?);
        let rim=outline.finish()?;
        let mut pixels=Pixmap::new(w as u32,h as u32)?;
        let stride=pm.width() as usize*4;
        let data=pm.data_mut();
        for (j,row) in pixels.data_mut().chunks_exact_mut(w as usize*4).enumerate() {
            let start=(y as usize+j)*stride+x as usize*4;
            row.copy_from_slice(&data[start..start+w as usize*4]);
        }
        Some(Self{transform,side,origin:(x,y),pixels,rim})
    }
}

fn cover(pm:&mut PixmapMut,tf:Transform,art:&Pixmap,side:f32,opacity:f32,cache:Option<&mut Option<CoverInterior>>) {
    if opacity<=0. {return;}
    let (w,h)=(art.width() as f32,art.height() as f32);
    let k=side/w.max(h);
    let pattern=Transform::from_row(k,0.,0.,k,-w*k*0.5,-h*k*0.5);
    let mut paint=Paint{anti_alias:true,..Default::default()};
    if let Some(path)=gfx::rrect(-w*k*0.5,-h*k*0.5,w*k,h*k,w.min(h)*k*0.13) {
        paint.set_color(Color::from_rgba8(0,0,0,(65.*opacity) as u8));
        pm.fill_path(&path,&paint,FillRule::Winding,tf.pre_translate(0.,1.3),None);
        paint.shader=Pattern::new(art.as_ref(),SpreadMode::Pad,FilterQuality::Bicubic,opacity,pattern);
        if let Some(saved)=cache.as_deref().and_then(Option::as_ref).filter(|s|s.transform==tf && s.side==side) {
            paint.shader.transform(tf);
            pm.fill_path(&saved.rim,&paint,FillRule::EvenOdd,Transform::identity(),None);
            gfx::blit_over(pm,&saved.pixels,saved.origin.0,saved.origin.1);
        } else {
            pm.fill_path(&path,&paint,FillRule::Winding,tf,None);
            if let Some(slot)=cache {
                *slot=CoverInterior::capture(pm,&path,tf,side);
            }
        }
        paint.set_color(Color::from_rgba8(255,255,255,(55.*opacity) as u8));
        pm.stroke_path(&path,&paint,&Stroke{width:0.72,..Default::default()},tf,None);
    }
}

/// 已栅格化的文字只做整数平移和淡入淡出。完全显示时走稀疏合成，过渡时跳过透明像素，
/// 对其余像素保留与原浮点 SourceOver 一致的运算顺序和舍入。
fn draw_text_layer(dst:&mut PixmapMut, text:&Pixmap, x:i32, y:i32, opacity:f32) {
    if opacity <= 0. { return; }
    if x < 0 || y < 0 {
        // 负原点裁剪时 tiny-skia 会延展另一端的边缘采样，交给原绘制路径处理。
        let paint=tiny_skia::PixmapPaint{opacity,..Default::default()};
        dst.draw_pixmap(x,y,text.as_ref(),&paint,Transform::identity(),None);
        return;
    }
    let (dw,dh)=(dst.width() as i32,dst.height() as i32);
    if x>=dw || y>=dh {return;}
    if opacity >= 1. {
        gfx::blit_over(dst,text,x,y);
        return;
    }
    let (sw,sh)=(text.width() as i32,text.height() as i32);
    let data=dst.data_mut();
    let span=(dw-x).min(sw) as usize*4;
    const UNIT:f32=1./255.;
    for row in 0..(dh-y).min(sh) {
        let from=(row*sw) as usize*4;
        let to=((y+row)*dw+x) as usize*4;
        let source=text.data()[from..from+span].chunks_exact(4);
        let target=data[to..to+span].chunks_exact_mut(4);
        for (s,d) in source.zip(target) {
            if s[3]==0 {continue;}
            let under=1.-s[3] as f32*UNIT*opacity;
            for (src,dst) in s.iter().zip(d) {
                let value=*dst as f32*UNIT*under+*src as f32*UNIT*opacity;
                *dst=(value*255.).round_ties_even() as u8;
            }
        }
    }
}

fn music_placeholder(plate:&mut Pixmap,h:f32,d:f32) {
    let (cx,art_side)=art_box(h,0.,0.);
    let side=(art_side*d).round();
    let pad=((h*d-side)*0.5).round();
    let left=(cx*d-side*0.5).round();
    if let Some(path)=gfx::rrect(left,pad,side,side,side*0.13) {
        let mut paint=Paint{anti_alias:true,..Default::default()};
        paint.set_color(Color::from_rgba8(146,67,225,235));
        plate.fill_path(&path,&paint,FillRule::Winding,Transform::identity(),None);
        label(plate,"♪",left,side,pad+side*0.5,side*0.54,600,false,true);
    }
}

fn metadata(dst:&mut Pixmap,m:&crate::widget_data::Media,extra:f32,h:f32,d:f32,dark:bool) {
    let x=((h+5.)*d).round();
    let limit=(extra*d-x-3.*d).max(1.);
    let two=h>=43. && !m.artist.trim().is_empty();
    let title_size=if m.title.chars().count()>27 && limit>210.*d {12.5}else{13.5};
    label(dst,&m.title,x,limit,h*d*if two{0.345}else{0.5},title_size*d,600,dark,false);
    if two {
        let gap=if m.playing && extra>=118. {20.*d}else{0.};
        label(dst,&m.artist,x+gap,limit-gap,h*d*0.68,11.5*d,400,dark,false);
    }
}

fn label(dst:&mut Pixmap,text:&str,x:f32,max:f32,cy:f32,size:f32,weight:i32,dark:bool,center:bool) {
    let f=gfx::Font{face:gfx::ui_face(),px:(size*2.).round() as i32,weight};
    let value=if dark {18}else{255};
    let mut s:String=text.chars().filter(|c|!c.is_control()).take(80).collect();
    if s.is_empty(){return;}
    let Some(img)=gfx::panel_text(&s,f,(value,value,value)) else{return};
    let mut img=img;
    if img.width() as f32>max {
        let mut hi=s.chars().count();
        let mut lo=0;
        let original=std::mem::take(&mut s);
        while lo<hi {
            let mid=(lo+hi).div_ceil(2);
            let test:String=original.chars().take(mid).chain(['…']).collect();
            if gfx::measure(&test,f).0 as f32<=max*2.-4. {lo=mid;}else{hi=mid-1;}
        }
        s=original.chars().take(lo).chain(['…']).collect();
        let Some(short)=gfx::panel_text(&s,f,(value,value,value)) else{return};
        img=short;
    }
    let xx=if center{x+0.5*(max-img.width() as f32)}else{x};
    draw_text_layer(&mut dst.as_mut(),&img,xx.round() as i32,(cy-img.height() as f32/2.).round() as i32,
        if weight<500{0.78}else{1.});
}

fn glyph(pm:&mut PixmapMut,tf:Transform,b:Button,ink:&Paint,t:f32) {
    let rect=|pm:&mut PixmapMut,x,y,w,h,r,stroke| {
        if let Some(path)=gfx::rrect(x,y,w,h,r) {
            if stroke {pm.stroke_path(&path,ink,&Stroke{width:1.65,..Default::default()},tf,None);}
            else {pm.fill_path(&path,ink,FillRule::Winding,tf,None);}
        }
    };
    match b {
        System=>{},
        Desktop=>{
            rect(pm,-9.,-7.,18.,12.,2.6,true);
            for sign in [-1.,1.] {
                let x=sign*(3.4+t*6.);
                rect(pm,x-2.65,-3.3+sign*(1.+3.*t),5.3,4.6,1.2,false);
            }
            rect(pm,-4.6,7.,9.2,1.7,0.85,false);
        }
        Overview=>{
            let split=1.8-3.5*t;
            rect(pm,-9.-t,-7.5-t,8.9-2.*t,6.6+split,1.7,true);
            rect(pm,2.9-2.*t,-7.5+t,6.1+3.*t,15.-2.*t,1.7,true);
            rect(pm,-9.-t,2.1+split-t,8.9-2.*t,5.4-split+2.*t,1.4,false);
        }
        Snip=>{
            for sx in [-1.,1.] { for sy in [-1.,1.] {
                let x=sx*(9.-1.7*t);
                let y=sy*(8.-1.7*t);
                let mut path=PathBuilder::new();
                path.move_to(x-4.5*sx,y);
                path.quad_to(x,y,x,y-4.5*sy);
                if let Some(p)=path.finish() {
                    pm.stroke_path(&p,ink,&Stroke{width:1.95,line_cap:tiny_skia::LineCap::Round,..Default::default()},tf,None);
                }
            }}
            rect(pm,-2.5,-2.5,5.,5.,2.5,true);
        }
        Lock=>{
            let mut hook=PathBuilder::new();
            hook.move_to(-4.,-1.);
            hook.line_to(-4.,-4.-t);
            hook.cubic_to(-4.,-10.-t,4.,-10.-t,4.,-4.-t);
            hook.line_to(4.,-1.-3.5*t);
            if let Some(p)=hook.finish() {
                pm.stroke_path(&p,ink,&Stroke{width:1.9,line_cap:tiny_skia::LineCap::Round,..Default::default()},tf,None);
            }
            rect(pm,-6.5,-1.5,13.,10.,2.5,true);
            rect(pm,-1.,1.5,2.,4.,1.,false);
        }
        _=>{
            let dir=if b==Previous {-1.}else{1.};
            let x=if b==PlayPause {-6.}else{-4.6};
            let tip=if b==PlayPause {8.}else{4.2};
            let h=if b==PlayPause {8.}else{6.5};
            let mut p=PathBuilder::new();
            p.move_to(x*dir,-h+1.5);
            p.quad_to(x*dir,-h-0.4,(x+1.7)*dir,-h+0.6);
            p.line_to(tip*dir,-1.25);
            p.quad_to((tip+2.)*dir,0.,tip*dir,1.25);
            p.line_to((x+1.7)*dir,h-0.6);
            p.quad_to(x*dir,h+0.4,x*dir,h-1.5);
            p.close();
            if let Some(path)=p.finish(){
                let spread=if b==PlayPause {0.}else{4.5};
                pm.fill_path(&path,ink,FillRule::Winding,tf.pre_translate(-spread,0.),None);
                if spread>0. {pm.fill_path(&path,ink,FillRule::Winding,tf.pre_translate(spread,0.),None);}
            }
        }
    }
}



#[test]
fn motion_settles_and_respects_reduced_motion() {
    let mut p=Panels::default();
    p.media=Some(crate::widget_data::Media{buttons:7,source:String::new(),title:"Test".into(),artist:String::new(),playing:true,art:None,liked:None});
    assert!(p.advance(0.016,Some(Next),None,false));
    assert!(p.motion.hot[2]>0. && p.motion.hot[2]<1.);
    for _ in 0..90 {p.advance(0.016,Some(Next),None,false);}
    assert!(!p.advance(0.016,Some(Next),None,false));
    assert_eq!(p.motion.play,1.);
    assert!(!p.advance(0.016,None,None,true));
    assert_eq!(p.motion.hot,[0.;8]);
}

#[test]
fn expanded_track_keeps_hit_boxes_aligned() {
    let panel=Layout::new(1920.,80.,61.,350.).unwrap().expanded(true);
    assert!(panel.extra>150.);
    for free in 216..=350 {
        let l=Layout::new(1920.,80.,61.,free as f64).unwrap().expanded(true);
        assert!(l.extra>0. && l.left>=0.);
        assert!(l.left+l.width(0)<=free as f64);
        for (j,btn) in [Previous,PlayPause,Next].into_iter().enumerate(){
            let x=l.left+l.transport()+6.+l.spacing(0)*(j as f64+0.5);
            assert_eq!(l.hit(x,80.),Some(btn));
            assert!(!l.over_heart(x,80.));
        }
    }
    assert!(panel.over_heart(panel.left+panel.width(0)-panel.height*0.46,80.));
    assert!(!panel.over_heart(panel.left+panel.transport()+6.,80.));
    assert!(panel.over_song(panel.left+16.,80.));
    assert!(!panel.over_song(960.,80.));
    assert_eq!(panel.left+panel.extra+12.+3.*panel.pitch,1920.-panel.right);
    assert_eq!(panel.hit(panel.left+panel.transport()+6.+2.5*panel.pitch,80.),Some(Next));
    assert_eq!(panel.hit(panel.left+16.,80.),None);
    assert_eq!(panel.hit(panel.left+panel.transport()+6.+1.5*panel.pitch,80.),Some(PlayPause));
    assert!(panel.left+panel.extra+12.+3.*panel.pitch<350.);
    assert_eq!(Layout::new(1280.,80.,61.,200.).unwrap().expanded(true).extra,0.);
}

#[test]
fn hidden_groups_release_layers() {
    let mut panels=Panels::default();
    for (free,status,weights,expected) in [
        (300.,false,[1.;4],[true,true]),
        (300.,false,[0.;4],[true,false]),
        (95.,true,[1.;4],[false,true])
    ] {
        let layout=Layout::for_dock(960.,40.,58.,free,weights,status).unwrap();
        panels.prepare(layout,Transform::identity(),1.,None,0,None);
        assert_eq!(panels.layers.each_ref().map(Option::is_some),expected);
    }
}
#[test]
fn beat_only_matches_full_controls() {
    let mut panels=Panels::default();
    let mut bg=Pixmap::new(840,192).unwrap();
    bg.fill(Color::from_rgba8(40,48,60,255));
    let mut layout=Layout::new(560.,32.,61.,330.).unwrap().expanded(true);
    layout.right=420.;
    panels.media=Some(crate::widget_data::Media{buttons:7,source:String::new(),title:"Test".into(),
        artist:"Artist".into(),playing:true,art:Some(std::sync::Arc::new(bg.clone())),liked:None});
    panels.motion.play=1.;
    let mut partial=Pixmap::new(840,192).unwrap();
    panels.draw(layout,&mut partial.as_mut(),Transform::from_scale(1.5,1.5),1.5,Some((&bg,0.,0.)),0,None);
    let before=partial.clone();
    panels.beat=17;
    let mut full=Pixmap::new(840,192).unwrap();
    panels.composite(layout,&mut full.as_mut(),1.5,2);
    let (k,_,_,_)=panels.layers[0].as_ref().unwrap();
    for y in k.y..k.y+k.h as i32 {
        let offset=((y*840+k.x)*4) as usize;
        partial.data_mut()[offset..offset+k.w as usize*4].fill(0);
    }
    panels.composite(layout,&mut partial.as_mut(),1.5,1);
    assert!(before.data()!=partial.data());
    assert!(partial.data()==full.data());
}

#[test]
#[ignore]
fn music_panel_snapshot() {
    use windows::Win32::System::Com::*;
    unsafe {let _=CoInitializeEx(None,COINIT_MULTITHREADED);}
    let mut panels=Panels::default();
    panels.media=crate::widget_data::test_song();
    if let Some(m)=&panels.media {
        println!("native=true, playing={}, cover={}, netease={}",m.playing,m.art.is_some(),crate::widget_data::netease(&m.source));
    } else {
        panels.media=Some(crate::widget_data::Media{buttons:7,source:String::new(),title:"晚风与远山 · Live".into(),
            artist:"Studio".into(),playing:false,art:None,liked:None});
    }
    let mut image=Pixmap::new(840,192).unwrap();
    for pass in 0..2 {
        let mut bg=Pixmap::new(840,192).unwrap();
        let shade=if pass==0 {44}else{211};
        bg.fill(Color::from_rgba8(shade+24,shade+6,shade,255));
        let start=pass*840*96*4;
        image.data_mut()[start..start+840*96*4].copy_from_slice(&bg.data()[..840*96*4]);
        let mut l=Layout::new(560.,32.+64.*pass as f64,61.,330.).unwrap().expanded(true);
        l.right=350.;
        if pass==1 {l=l.extend(1.);}
        panels.inside=pass==1;
        if pass==1 {panels.proximity(Some(l),l.right,l.cy);}
        panels.accent=palette(panels.media.as_ref().and_then(|m|m.art.as_deref()));
        panels.point(if pass==1 {l.light_at(l.left+l.transport()+6.+1.5*l.pitch,l.cy)}else{None});
        panels.media.as_mut().unwrap().playing=pass==1;
        if pass==1 {println!("timeline={}",crate::widget_data::dock_progress(panels.media.as_ref().unwrap()).is_some());}
        panels.media.as_mut().unwrap().liked=Some(pass==1);
        for _ in 0..14 {panels.advance(0.016,if pass==1 {Some(Heart)}else{None},None,false);}
        panels.draw(l,&mut image.as_mut(),Transform::from_scale(1.5,1.5),1.5,Some((&bg,0.,0.)),pass as u64,None);
    }
    assert!(gfx::save_png("target/music_panel.png",840,192,image.data()));
}

#[test]
fn reversing_wing_settles_and_cancels_press() {
    let mut p=Panels::default();
    for frames in [2,5,12,30] {
        p.point(Some((1,40.,22.)));
        for _ in 0..frames {p.advance(0.016,Some(Desktop),None,false);}
        let w=p.wing();
        p.point(None);
        p.advance(0.016,None,None,false);
        assert!((w-p.wing()).abs()<0.25);
        for _ in 0..65 {p.advance(0.016,None,None,false);}
        assert_eq!(p.wing(),0.);
        assert!(!p.advance(0.016,None,None,false));
    }
    for _ in 0..50 {p.advance(0.016,Some(Lock),Some(Lock),false);}
    assert_eq!(p.motion.hold,1.);
    p.advance(0.016,None,None,true);
    assert_eq!(p.motion.hold,0.);
}

#[test]
fn glass_pull_keeps_original_rim() {
    for scale in [1,2,3] {
        let (w,h)=(120*scale,61*scale);
        for radius in [20.,29.] {
            let mut p=Pixmap::new(w,h).unwrap();
            let r=radius*scale as f32;
            let path=gfx::rrect(0.,0.,w as f32,h as f32,r).unwrap();
            let mut ink=Paint{anti_alias:true,..Default::default()};
            ink.set_color(Color::from_rgba8(70,50,118,219));
            p.fill_path(&path,&ink,FillRule::Winding,Transform::identity(),None);
            ink.set_color(Color::from_rgba8(220,221,255,200));
            p.stroke_path(&path,&ink,&Stroke{width:1.1*scale as f32,..Default::default()},Transform::identity(),None);
            for (i,px) in p.data_mut().chunks_exact_mut(4).enumerate() {
                if px[3]==219 {px[0]=(i%w as usize%110) as u8;}
            }
            let old=p.clone();
            for right in [true,false] {
                shoulder(&mut p.as_mut(),(0,0,w as i32,h as i32),right,1.,r);
            }
            for (a,b) in old.data().chunks_exact(4).zip(p.data().chunks_exact(4)) {
                assert_eq!(a[3],b[3]);
                if a[3]!=219 {assert_eq!(a,b);}
            }
            assert!(p.data()!=old.data());
        }
    }
}

#[test]
fn optical_layers_preserve_alpha_and_clip_offscreen() {
    let mut scene=Pixmap::new(400,60).unwrap();
    scene.fill(Color::from_rgba8(120,84,69,255));
    transmit(&mut scene);
    let base=scene.clone();
    spill(&mut scene.as_mut(),(0,0,400,60),[24,128,255,120]);
    assert!(scene.data()[0]>base.data()[0]);
    assert_eq!(&scene.data()[1200..1600],&base.data()[1200..1600]);
    for (a,b) in scene.data().chunks_exact(4).zip(base.data().chunks_exact(4)) {
        assert_eq!(a[3],b[3]);
    }
    for x in [-500,-25,0,370,460] {
        let rect=(x,-10,160,80);
        spill(&mut scene.as_mut(),rect,[210,154,83,150]);
        for right in [false,true] {shoulder(&mut scene.as_mut(),rect,right,1.,30.);}
    }
    assert!(scene.data().chunks_exact(4).all(|p|p[..3].iter().all(|c|*c<=p[3])));
}

#[test]
fn rapid_transfers_settle_without_idle_repaint() {
    let mut p=Panels::default();
    let layout=Layout::new(1920.,80.,61.,330.).unwrap();
    p.media=Some(crate::widget_data::Media{buttons:7,source:String::new(),title:"Test".into(),
        artist:String::new(),playing:true,art:Some(std::sync::Arc::new(Pixmap::new(4,4).unwrap())),liked:None});
    p.old_accent=[250,128,36];p.accent=[35,100,244];
    p.motion.tint=1.;
    for n in 0..1200 {
        let x=if n%40<20 {layout.free-8.}else{layout.right};
        p.proximity(Some(layout),x,80.);
        p.point(layout.light_at(x,80.));
        p.advance(0.008,None,None,false);
        assert!(p.edge.iter().all(|v|(0.0..=1.0).contains(v)));
    }
    assert_eq!(p.ambient(),[35,100,244,120]);
    p.proximity(None,0.,0.);
    p.point(None);
    p.media=None;
    for _ in 0..180 {p.advance(0.016,None,None,false);}
    let rev=p.revision;
    assert_eq!(p.ambient(),[0;4]);
    assert_eq!(p.edge,[0.,0.]);
    assert!(!p.advance(0.016,None,None,false));
    assert_eq!(rev,p.revision);
}

#[test]
fn wing_retraction_matches_full_pixels() {
    let mut p=Panels::default();
    let mut bg=Pixmap::new(1000,90).unwrap();
    bg.fill(Color::from_rgba8(71,51,32,255));
    let scene=Some((&bg,0.,0.));
    let mut sf=gfx::Surface::new(1000,90).unwrap();
    sf.bytes().fill(0);
    let layout=Layout::new(1000.,45.,61.,270.).unwrap();
    p.draw(layout,&mut sf.pixmap(),Transform::identity(),1.,scene,1,None);
    for t in [0.26,0.76,1.014,1.,0.35,0.72,0.] {
        let l=layout.extend(t);
        p.revision+=1;
        // A null window has no compositor. Compare the DIB before presentation.
        let _=p.refresh_controls(l,&mut sf,windows::Win32::Foundation::HWND::default(),1.,scene,1,None);
        let mut full=Pixmap::new(1000,90).unwrap();
        Panels::default().draw(l,&mut full.as_mut(),Transform::identity(),1.,scene,1,None);
        assert!(sf.bytes()==full.data(),"partial mismatch at {t}");
    }
}

#[test]
fn shortcut_margins_and_revealing_buttons_keep_the_panel_active_without_clicking() {
    let layout = Layout::new(1600., 94., 60., 350.).unwrap().extend(0.35);
    for x in [layout.right + 2., layout.right + 6. + 2.3 * layout.pitch] {
        assert_eq!(layout.hit(x, layout.cy), None);
        assert_eq!(layout.light_at(x, layout.cy).map(|p| p.0), Some(1));
    }
    assert!(layout.light_at(layout.right - 1., layout.cy).is_none());
}

#[test]
fn extra_actions_follow_visible_glass() {
    let p=Layout::new(1920.,80.,61.,320.).unwrap();
    for (i,btn) in [Desktop,Overview,Snip,Lock].into_iter().enumerate() {
        let x=p.right+6.+(i as f64+0.5)*p.pitch;
        assert_eq!(p.extend(1.).hit(x,80.),Some(btn));
        assert_eq!(p.extend(0.7).hit(x,80.),(i<2).then_some(btn));
        assert!(p.extend(1.).light_at(x,80.).is_some());
    }
    assert_eq!(Layout::new(1280.,80.,61.,200.).unwrap().extend(1.).wing,0.);
    let q=p.expanded(false);
    assert!(q.width(0)<p.width(0));
    assert_eq!(q.hit(q.left+q.width(0)/2.,80.),Some(PlayPause));
}

#[test]
fn all_right_masks_pack_and_hit(){
    for mask in 0..16{
        let p=Layout::new(1600.,80.,61.,360.).unwrap().actions(std::array::from_fn(|i|((mask>>i)&1) as f32)).extend(1.);
        let mut n=0;
        for (i,b) in [Desktop,Overview,Snip,Lock].into_iter().enumerate(){
            if mask&(1<<i)!=0{assert_eq!(p.hit(p.right+6.+(n as f64+0.5)*p.pitch,80.),Some(b));n+=1;}
        }
        assert_eq!(p.width(1),if n==0{0.}else{12.+p.pitch*n as f64});
    }
}

#[test]
fn buttons_match_drawn_positions_and_fold_on_narrow_screens() {
    assert!(Layout::new(1280.,80.,61.,110.).is_none());
    let p=Layout::new(1920.,80.,61.,320.).unwrap();
    for (start,buttons) in p.groups() {
        for (i,&button) in buttons.iter().enumerate() {
            let x=start+6.+(i as f64+0.5)*p.pitch;
            assert_eq!(p.hit(x,80.),Some(button));
            assert_eq!(p.hit(x,51.),None);
        }
    }
    assert_eq!(p.hit(960.,80.),None);
}

#[test]
fn media_hover_never_collapses_at_old_threshold(){
    for height in [44.,50.,61.,64.]{
        let mut p=Panels::default();
        p.media=Some(crate::widget_data::Media{source:"cloudmusic.exe".into(),title:"Test".into(),
            artist:"Artist".into(),buttons:7,art:None,playing:true,liked:Some(false)});
        let mut buf=Pixmap::new(1200,96).unwrap();
        for n in 0..72 {
            p.inside=n%24<12;
            p.advance(0.016,None,None,false);
            let free=276.+(n as f64*0.2).sin()*32.;
            let l=Layout::new(1200.,48.,height,free).unwrap().expanded(true);
            assert!(l.extra>0.);
            p.draw(l,&mut buf.as_mut(),Transform::identity(),1.,None,0,None);
            assert!(p.caption.is_some());
        }
    }
}

#[cfg(test)]
fn preview_player()->Panels {
    let mut art=Pixmap::new(96,96).unwrap();
    for (i,c) in art.data_mut().chunks_exact_mut(4).enumerate() {
        let x=(i%96) as f32;
        let y=(i/96) as f32;
        let mut color=[195,(106.+y) as u8,248,255];
        if (x-62.).hypot(y-34.)<17. {color=[184,242,255,255];}
        for j in 0..4 {
            if y>47.+11.*j as f32+9.*(x*0.057+j as f32*2.).sin() {
                color=[180-j*22,108-j*23,167-j*41,255];
            }
        }
        c.copy_from_slice(&color);
    }
    let mut p=Panels::default();
    p.media=Some(crate::widget_data::Media{buttons:7,source:"cloudmusic.exe".into(),
        title:"晚风与远山".into(),artist:"Yunine Studio".into(),playing:true,art:Some(std::sync::Arc::new(art)),liked:Some(true)});
    p.accent=palette(p.media.as_ref().and_then(|m|m.art.as_deref()));
    p
}

#[test]
fn dwell_reverses_and_rests() {
    let mut p=preview_player();
    p.inside=true;
    for _ in 0..20 {p.advance(0.016,None,None,false);}
    assert_eq!(p.lift(),0.);
    for _ in 0..7 {p.advance(0.016,None,None,false);}
    let t=p.lift();
    assert!(t>0. && t<1.);
    p.inside=false;
    p.advance(0.016,None,None,false);
    assert!((t-p.lift()).abs()<0.16);
    for _ in 0..80 {p.advance(0.016,None,None,false);}
    assert_eq!(p.lift(),0.);
    assert!(!p.advance(0.016,None,None,false));
    p.inside=true;
    assert!(!p.advance(0.016,None,None,true));
    assert_eq!(p.lift(),1.);
    p.media=None;
    p.advance(0.016,None,None,true);
    assert_eq!(p.lift(),0.);
}

#[cfg(test)]
mod repaint_tests {
    use super::*;
    use tiny_skia::PixmapPaint;

    #[test]
    fn cached_cover_keeps_bicubic_edges_over_changing_backgrounds() {
        let mut artwork=Pixmap::new(96,96).unwrap();
        for (i,p) in artwork.data_mut().chunks_exact_mut(4).enumerate() {
            p.copy_from_slice(&[(i*3) as u8,(i/96) as u8,(i*17) as u8,255]);
        }
        let art=std::sync::Arc::new(artwork);
        let mut cache=CoverCache::default();
        for dpi in [1.0,1.25,1.5,2.] {
            for side in [43.375,61.] {
                let tf=Transform::from_scale(dpi,dpi).pre_translate(47.25,61.31);
                for base in [[30,52,131,233],[124,220,6,235],[52,59,66,255]] {
                    let mut expected=Pixmap::new(188,211).unwrap();
                    expected.fill(Color::from_rgba8(base[0],base[1],base[2],base[3]));
                    let mut actual=expected.clone();
                    cover(&mut expected.as_mut(),tf,&art,side,1.,None);
                    cover(&mut actual.as_mut(),tf,&art,side,1.,cache.for_art(&art));
                    let mismatch=expected.data().iter().zip(actual.data()).position(|(a,b)|a!=b);
                    assert_eq!(mismatch,None,"dpi={dpi}, side={side}");
                    assert!(cache.interior.is_some());
                }
            }
        }
        let transparent=std::sync::Arc::new(Pixmap::new(96,96).unwrap());
        assert!(cache.for_art(&transparent).is_none());
        assert!(cache.interior.is_none());
    }

    #[test]
    fn fading_text_matches_the_original_compositor_when_clipped() {
        let mut text=Pixmap::new(155,57).unwrap();
        for (i,p) in text.data_mut().chunks_exact_mut(4).enumerate() {
            let a=(i%256) as u8;
            p.copy_from_slice(&[a/3,a/2,a,a]);
        }
        let mut base=Pixmap::new(178,73).unwrap();
        for (i,p) in base.data_mut().chunks_exact_mut(4).enumerate() {
            let a=(i%257) as u8;
            p.copy_from_slice(&[a,a/5,a/9,a]);
        }
        for (x,y) in [(-16,8),(6,-9),(98,68),(12,11)] {
            for opacity in [0.,0.05,0.28,0.5,0.75,0.96,1.] {
                let mut reference=base.clone();
                let mut actual=base.clone();
                reference.draw_pixmap(x,y,text.as_ref(),&PixmapPaint{opacity,..Default::default()},Transform::identity(),None);
                draw_text_layer(&mut actual.as_mut(),&text,x,y,opacity);
                assert!(reference.data()==actual.data(),"offset=({x},{y}), opacity={opacity}");
            }
        }
    }

    #[test]
    fn transmission_spans_match_per_pixel_rim_strength() {
        for (width,height) in [(3,19),(81,61),(400,101),(632,310)] {
            let mut actual=Pixmap::new(width,height).unwrap();
            for (i,p) in actual.data_mut().chunks_exact_mut(4).enumerate() {
                let a=i as u8;
                p.copy_from_slice(&[a,a/2,a/3,a]);
            }
            let mut reference=actual.clone();
            transmit(&mut actual);
            for (i,p) in reference.data_mut().chunks_exact_mut(4).enumerate() {
                let (x,y)=(i as u32%width,i as u32/width);
                let u=x.min(width-1-x) as f32/height as f32*6.;
                let v=y.min(height-1-y) as f32/height as f32*6.;
                let t=u.min(v).min(1.);
                let gain=246-(36.*t*t*(3.-2.*t)) as u16;
                for c in p {*c=((*c as u16*gain+128)>>8) as u8;}
            }
            assert!(actual.data()==reference.data(),"{width}x{height}");
        }
    }

    fn player() -> Panels {
        let mut panel = preview_player();
        panel.motion.play = 1.;
        panel.motion.controls = 1.;
        panel.motion.ambient = 1.;
        panel
    }

    #[test]
    fn resting_controls_reuse_only_current_ink_on_a_clear_destination() {
        let layout=Layout::new(1000.,114.,61.,390.).unwrap().expanded(true);
        let mut panel=player();
        panel.motion.controls=0.;
        let mut scene=Pixmap::new(1000,180).unwrap();
        scene.fill(Color::from_rgba8(44,90,155,255));
        let background=Some((&scene,0.,0.));
        let mut reference=Pixmap::new(1000,180).unwrap();
        for pass in 0..3 {
            let mut frame=Pixmap::new(1000,180).unwrap();
            panel.draw(layout,&mut frame.as_mut(),Transform::identity(),1.,background,1,None);
            if pass==0 {reference=frame;} else {assert!(frame.data()==reference.data());}
        }
        assert!(panel.resting.iter().all(|s|s.stamp.is_some()));
        let mut tinted=Pixmap::new(1000,180).unwrap();
        tinted.fill(Color::from_rgba8(84,77,12,234));
        let mut full=tinted.clone();
        panel.composite(layout,&mut full.as_mut(),1.,2);
        panel.draw(layout,&mut tinted.as_mut(),Transform::identity(),1.,background,1,None);
        assert!(full.data()==tinted.data());
        panel.beat=31;
        let mut next=Pixmap::new(1000,180).unwrap();
        let mut expected=next.clone();
        panel.composite(layout,&mut expected.as_mut(),1.,2);
        panel.draw(layout,&mut next.as_mut(),Transform::identity(),1.,background,1,None);
        assert!(expected.data()==next.data() && expected.data()!=reference.data());
        panel.point(Some((1,11.,17.)));
        assert!(panel.resting[0].stamp.is_some() && panel.resting[1].stamp.is_none());
        panel.release_resting();
        assert!(panel.resting.iter().all(|s|s.pixels.is_empty()));
    }

    #[test]
    fn retracting_hot_action_clears_the_previous_halo() {
        let layout=Layout::new(1000.,64.,61.,350.).unwrap();
        let mut panels=Panels::default();
        panels.motion.hot[Lock as usize]=0.92;
        let mut surface=gfx::Surface::new(1000,110).unwrap();
        surface.bytes().fill(0);
        panels.draw(layout.extend(1.),&mut surface.pixmap(),Transform::identity(),1.,None,0,None);
        for amount in [0.87,0.72,0.61,0.54,0.41,0.25,0.] {
            let step=layout.extend(amount);
            panels.repaint_groups(step,&mut surface,1.,None,0,None).unwrap();
            let mut full=Pixmap::new(1000,110).unwrap();
            panels.composite(step,&mut full.as_mut(),1.,2);
            assert!(surface.bytes()==full.data(),"wing={amount}");
        }
    }

    #[test]
    fn reversing_player_matches_full_pixels_at_mixed_dpi() {
        for dpi in [1.0_f32, 1.25, 1.5, 2.] {
            let (width, height) = ((1000. * dpi) as u32, (182. * dpi).round() as u32);
            let layout = Layout::new(1000., 140., 61., 390.).unwrap().expanded(true);
            let mut scene = Pixmap::new(width, height).unwrap();
            for (i, pixel) in scene.data_mut().chunks_exact_mut(4).enumerate() {
                pixel.copy_from_slice(&[(i / width as usize) as u8, 77, (i % 232) as u8, 255]);
            }
            let backdrop = Some((&scene, 0., 0.));
            let mut surface = gfx::Surface::new(width, height).unwrap();
            surface.bytes().fill(0);
            let mut partial = player();
            let mut full = player();
            let scale = Transform::from_scale(dpi, dpi);
            partial.draw(layout, &mut surface.pixmap(), scale, dpi, backdrop, 1, None);
            for lift in [0.035, 0.36, 0.96, 1., 0.75, 0.23, 0.62, 0.08, 0.] {
                let next = layout.lift(lift);
                let regions = partial.repaint_groups(next, &mut surface, dpi, backdrop, 1, None).unwrap();
                assert!(regions[0].is_some() && regions[1].is_none());
                let mut expected = Pixmap::new(width, height).unwrap();
                full.draw(next, &mut expected.as_mut(), scale, dpi, backdrop, 1, None);
                assert!(surface.bytes() == expected.data(), "dpi={dpi}, lift={lift}");
            }
        }
    }

    #[test]
    fn controls_keep_independent_damage_and_reject_stale_glass() {
        let mut panel = player();
        let layout = Layout::new(1000., 130., 61., 390.).unwrap().expanded(true);
        let scene = Pixmap::new(1000, 180).unwrap();
        let backdrop = Some((&scene, 0., 0.));
        let mut surface = gfx::Surface::new(1000, 180).unwrap();
        surface.bytes().fill(0);
        panel.draw(layout, &mut surface.pixmap(), Transform::identity(), 1., backdrop, 5, None);
        let wing = layout.extend(0.6);
        let dirty = panel.repaint_groups(wing, &mut surface, 1., backdrop, 5, None).unwrap();
        assert!(dirty[0].is_none() && dirty[1].is_some());
        panel.beat = 1;
        let dirty = panel.repaint_groups(layout, &mut surface, 1., backdrop, 5, None).unwrap();
        assert!(dirty.iter().all(Option::is_some));
        let before = surface.bytes().to_vec();
        assert!(panel.repaint_groups(wing, &mut surface, 1., None, 5, None).is_none());
        assert!(panel.repaint_groups(wing, &mut surface, 1., backdrop, 6, None).is_none());
        assert!(panel.repaint_groups(wing, &mut surface, 1., backdrop, 5, Some((0, 1, 2, 3))).is_none());
        assert_eq!(surface.bytes(), before.as_slice());
    }
}

#[test]
fn player_progress_clears_hover_and_hit_area() {
    for height in 43..=64 {
        for room in 58..=94 {
            let h=height as f64;
            let base=Layout::new(1200.,room as f64+4.+h*0.5,h,330.).unwrap().expanded(true);
            for i in 0..=40 {
                let l=base.lift(i as f32/40.);
                let (scale,bar)=l.player_header();
                if i==40 {assert!(bar.is_some());}
                if let Some((y,_))=bar {
                    assert!(y>=76.*scale);
                    let bottom=l.cy-h*0.5-l.rise+y as f64+3.;
                    assert_eq!(l.hit(l.left+l.width(0)*0.5,bottom),None);
                    let radius=if h>=46. {h*0.262+0.35} else {(l.spacing(0)-6.)*0.56};
                    for dpi in [1.0_f64,1.25,1.5,1.75,2.,2.5,3.] {
                        assert!(((l.cy-1.7-radius)*dpi).floor()-(bottom*dpi).ceil()>=4.);
                    }
                }
            }
        }
    }
}

#[test]
fn player_lift_preserves_transport_and_heart() {
    let l=Layout::new(1200.,122.,61.,330.).unwrap().expanded(true);
    let x=l.left+l.width(0)*0.5;
    for i in 0..=20 {
        let a=l.lift(i as f32/20.);
        assert_eq!(a.hit(x,l.cy),Some(PlayPause));
        assert!(a.over_heart(l.left+l.width(0)-28.,l.cy));
        assert!(a.over_song(x,l.cy-a.rise));
        assert!(a.cy-a.rise-l.height*0.5>=4.);
        assert_eq!(a.hit(x,l.cy-42.),None);
    }
}

#[test]
#[ignore]
fn player_stages_snapshot() {
    let mut p=preview_player();
    let mut bg=Pixmap::new(690,640).unwrap();
    for (i,c) in bg.data_mut().chunks_exact_mut(4).enumerate() {
        let a=1.-((i%690) as f32-130.).hypot((i/690) as f32-340.)/640.;
        c.copy_from_slice(&[(70.+83.*a) as u8,(37.+33.*a) as u8,(23.+47.*a) as u8,255]);
    }
    let mut out=bg.clone();
    for (n,(cy,frames)) in [(39.,50),(113.,16),(271.,60)].into_iter().enumerate() {
        p.inside=n>0;
        for _ in 0..frames {p.advance(0.016,None,None,false);}
        let l=Layout::new(1200.,115.5,61.,330.).unwrap().expanded(true).lift(p.lift());
        p.draw(l,&mut out.as_mut(),Transform::from_scale(2.,2.).post_translate(0.,(cy-115.5)*2.),2.,Some((&bg,0.,0.)),1,None);
    }
    assert!(gfx::save_png("target/player-stages.png",690,640,out.data()));
}
