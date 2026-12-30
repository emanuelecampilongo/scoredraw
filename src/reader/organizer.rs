use super::*;
use crate::canvas::TextStyle;
use std::{collections::HashSet,path::Path};
use crate::pdf_edit::page_structure::{self,Origin,Plan};

pub(crate) const IMPORT:u32=WM_APP+47;
pub(crate) const APPLY:u32=WM_APP+48;
pub(crate) const RESULT:u32=WM_APP+49;
pub(crate) const ADD:u32=WM_APP+50;
pub(crate) const EXIT:u32=WM_APP+51;

fn page_summary(count: usize, selected: usize, compact: bool, english: bool) -> String {
    let pages = match (english, count) {
        (true, 1) => "page",
        (true, _) => "pages",
        (false, 1) => "pagina",
        (false, _) => "pagine",
    };
    if compact {
        return format!("{count} {pages} · {selected} sel.");
    }
    let label = match (english, selected) {
        (true, _) => "selected",
        (false, 1) => "selezionata",
        (false, _) => "selezionate",
    };
    format!("{count} {pages}  ·  {selected} {label}")
}

pub(super) struct Organizer {
    pub plan:Plan,
    source:ScoreFile,
    session:u64,
    grab:Option<Grab>,
    gap:Option<usize>,
    rotate_menu:bool,
    rotate_progress:f32,
    rotate_frame:Instant,
    menu_press:Option<(u32,Action)>,
    job:Option<mpsc::Receiver<std::result::Result<JobResult,String>>>,
    close_window_after_save:bool,
    rotated:RefCell<HashMap<(PageKey,i64),Arc<Frame>>>,
}
struct Grab { id:u32,origin:POINT,scroll:i32,drag:bool,moved:bool,bar:Option<(overlay::Scrollbar,i32)>,index:Option<usize> }
enum JobResult { Imported(ScoreFile,u32), Saved{source:PathBuf,index:u32} }
#[derive(Clone,Copy,PartialEq,Eq)]
enum Action { Add,Rotate,Left,Right,Duplicate,Delete,Undo,Redo,Apply,Cancel }
impl Action {
    fn label(self)->&'static str{match self{
        Self::Add=>tr!("Aggiungi","Add"),Self::Rotate=>tr!("Ruota","Rotate"),Self::Left=>tr!("Ruota 90° a sinistra","Rotate 90° left"),Self::Right=>tr!("Ruota 90° a destra","Rotate 90° right"),
        Self::Duplicate=>tr!("Duplica","Duplicate"),Self::Delete=>tr!("Elimina","Delete"),
        Self::Undo=>tr!("Annulla","Undo"),Self::Redo=>tr!("Ripeti","Redo"),Self::Apply=>tr!("Applica e salva","Apply and save"),Self::Cancel=>tr!("Esci","Exit")
    }}
    fn glyph(self)->Glyph{match self{Self::Add=>Glyph::Plus,Self::Left=>Glyph::RotatePageLeft,Self::Right=>Glyph::RotatePageRight,
        Self::Rotate=>Glyph::RotatePageRight,Self::Duplicate=>Glyph::Copy,Self::Delete=>Glyph::Trash,Self::Undo=>Glyph::Undo,Self::Redo=>Glyph::Redo,
        Self::Apply=>Glyph::Save,Self::Cancel=>Glyph::X}}
}
struct OrganizerLayout{grid:Grid,buttons:Vec<(Action,RECT)>,title:RECT,summary:RECT,hint:RECT,history_divider:Option<RECT>}
impl OrganizerLayout {
    fn new(layout:&Layout)->Self{
        let v=layout.viewport;let px=|n|layout.px(n);
        let left=v.left+px(14);let right=v.right-px(14);
        let width=(right-left).max(1);let mut grid=Grid::new(layout,false,false);
        let y=v.top+px(59);let h=px(40);let gap=px(6);
        let close=rect(right-px(40),v.top+px(11),px(40),h);
        let narrow=width<px(385);
        let apply_width=px(150).min(width/2);
        let mut apply=rect(close.left-apply_width-gap,close.top,apply_width,h);
        let title=RECT{left,right:if narrow{close.left-gap}else{apply.left-gap},top:close.top,bottom:close.bottom};
        let mut buttons=vec![(Action::Cancel,close)];
        // A compact, adjacent icon-only history group, separated by a rule.
        let (bottom,history_divider)=if width>=px(570) {
            let mut x=left;
            for (action,w) in [(Action::Add,105),(Action::Rotate,121),(Action::Duplicate,111),(Action::Delete,106)] {
                let bw=px(w);buttons.push((action,rect(x,y,bw,h)));x+=bw+gap;
            }
            let history=x+px(11);
            buttons.extend([(Action::Undo,rect(history,y,h,h)),(Action::Redo,rect(history+h+gap,y,h,h))]);
            (y+h,Some(rect(x+px(2),y+px(6),px(1),h-px(12))))
        }else{
            // On narrow layouts keep the icons right beside the two editing columns.
            let bw=((width-h-4*gap)/2).min(px(145)).max(1);
            for (col,actions) in [[Action::Add,Action::Duplicate],[Action::Rotate,Action::Delete]].into_iter().enumerate(){
                let x=left+col as i32*(bw+gap);
                for (row,action) in actions.into_iter().enumerate(){
                    buttons.push((action,rect(x,y+row as i32*(h+gap),bw,h)));
                }
            }
            let end=left+2*bw+gap;
            let history=end+3*gap;
            buttons.extend([(Action::Undo,rect(history,y,h,h)),(Action::Redo,rect(history,y+h+gap,h,h))]);
            (y+2*h+gap,Some(rect(end+gap+gap/2,y+px(6),px(1),2*h+gap-px(12))))
        };
        let mut summary=rect(left,bottom+px(5),width,px(31));
        if narrow {
            apply=rect(right-apply_width,bottom+px(5),apply_width,h);
            summary.right=apply.left-gap;summary.bottom=apply.bottom;
        }
        buttons.push((Action::Apply,apply));
        let hint=rect(left,summary.bottom.max(bottom)+px(2),width,px(22));
        grid.list.top=hint.bottom+px(6);
        Self{grid,buttons,title,summary,hint,history_divider}
    }
    fn hit(&self,p:POINT)->Option<Action>{self.buttons.iter().find(|(_,r)|inside(*r,p)).map(|(a,_)|*a)}
    fn rotation_bounds(&self,layout:&Layout)->RECT {
        let items=self.rotations(layout);
        let px=layout.px(3);
        RECT{left:items[0].1.left-px,top:items[0].1.top-px,right:items[0].1.right+px,bottom:items[1].1.bottom+px}
    }
    fn rotations(&self,layout:&Layout)->[(Action,RECT);2]{
        let Some((_,button))=self.buttons.iter().find(|(a,_)|*a==Action::Rotate)else{unreachable!()};
        let width=layout.px(235).min(layout.viewport.right-layout.viewport.left-layout.px(20));
        let x=button.left.min(layout.viewport.right-width-layout.px(8));let y=button.bottom+layout.px(4);
        [(Action::Left,rect(x,y,width,layout.px(40))),(Action::Right,rect(x,y+layout.px(40),width,layout.px(40)))]
    }
}
const ROTATE_MENU_TIME: f32 = 0.12;
fn menu_reveal(bounds: RECT, progress: f32) -> RECT {
    let ease = 1.0 - (1.0 - progress.clamp(0.0, 1.0)).powi(3);
    RECT { bottom: bounds.top + ((bounds.bottom - bounds.top) as f32 * ease).round() as i32, ..bounds }
}
impl Organizer {
    fn set_rotate_menu(&mut self, open: bool) {
        self.rotate_menu = open;
        self.rotate_frame = Instant::now();
        if !open { self.menu_press = None; }
    }
}
fn controls_enabled(org:&Organizer,action:Action)->bool{
    if org.job.is_some(){return false}
    match action{
        Action::Rotate|Action::Left|Action::Right|Action::Duplicate=>!org.plan.selected.is_empty(),
        Action::Delete=>!org.plan.selected.is_empty()&&org.plan.selected.len()<org.plan.pages.len(),
        Action::Undo=>org.plan.can_undo(),Action::Redo=>org.plan.can_redo(),_=>true
    }
}
fn page_handle(card:RECT,layout:&Layout)->RECT{rect(card.left+layout.px(7),card.bottom-layout.px(32),layout.px(34),layout.px(29))}
fn page_check(card:RECT,layout:&Layout)->RECT{rect(card.right-layout.px(35),card.top+layout.px(6),layout.px(28),layout.px(28))}
fn origin_key(reader:&Reader,origin:&Origin)->Option<PageKey>{if let Origin::Original(n)=origin{Some(reader.grid_key(*n))}else{None}}
fn turn_frame(frame:&Frame,turn:i64)->Frame{
    if turn==0{return Frame{width:frame.width,height:frame.height,pixels:frame.pixels.clone()}}
    let(w,h)=(frame.width as usize,frame.height as usize);
    let(nw,nh)=if turn%180==0{(w,h)}else{(h,w)};
    let mut pixels=vec![0;frame.pixels.len()];
    for y in 0..h{for x in 0..w{
        let(nx,ny)=match turn{90=>(h-1-y,x),180=>(w-1-x,h-1-y),270=>(y,w-1-x),_=>(x,y)};
        let dst=(ny*nw+nx)*4;let src=(y*w+x)*4;pixels[dst..dst+4].copy_from_slice(&frame.pixels[src..src+4]);
    }}
    Frame{width:nw as i32,height:nh as i32,pixels}
}
fn same_path(a:&Path,b:&Path)->bool{
    let key=|p:&Path|sessions::path_key(&p.canonicalize().unwrap_or_else(|_|p.to_path_buf()));
    key(a)==key(b)
}
impl Reader {
    pub(in crate::reader) fn organizer_open(&self)->bool{self.browser.organizer.is_some()}
    pub(in crate::reader) fn organizer_busy(&self)->bool{self.browser.organizer.as_ref().is_some_and(|o|o.job.is_some())}
    pub(in crate::reader) fn has_page_editor(&self)->bool {
        !self.concert&&self.scores.len()==1&&self.current_score().is_some_and(|score|score.source.is_some()&&score.pdf_count>0&&score.count==score.pdf_count)
    }
    pub(in crate::reader) fn can_organize_pages(&self)->bool{
        self.has_page_editor()&&self.can_save_annotations()&&!self.organizer_open()
    }
    fn structure_guard(&self,source:&ScoreFile)->std::result::Result<(),String>{
        if self.workspace.tabs.iter().enumerate().any(|(i,tab)|i!=self.workspace.active&&tab.entries.iter().any(|e|e.pdf_path().is_some_and(|p|same_path(p,&source.path)))) {
            return Err(tr!("Chiudi le altre schede o scalette che contengono questo PDF prima di riorganizzarlo.",
            "Close other tabs or setlists containing this PDF before reorganizing it.").into());
        }
        let Some(store)=&self.store else{return Err(tr!("Archivio non disponibile.","Storage is unavailable.").into())};
        if store.setlists().map_err(|e|e.to_string())?.iter().any(|list|list.scores.iter().any(|e|e.range().is_some()&&e.pdf_path().is_some_and(|p|same_path(p,&source.path)))){
            return Err(tr!("Questo PDF è usato in una scaletta con un intervallo di pagine. Rimuovi l'intervallo o crea una copia prima di riorganizzarlo.",
                "This PDF is used by a setlist page range. Remove the range or make a copy before reorganizing it.").into());
        }
        Ok(())
    }
    pub(in crate::reader) fn start_organizer(&mut self,hwnd:HWND){
        if !self.can_organize_pages(){self.notify(hwnd,tr!("Apri il PDF separatamente per organizzare le pagine.","Open the PDF separately to organize its pages.").into());return;}
        let Some(score)=self.current_score() else{return};
        let Some(source)=score.source.clone() else{return};let count=score.pdf_count;
        if let Err(error)=self.structure_guard(&source){self.notify(hwnd,error);return}
        self.ink.cancel_contact();
        self.cancel_document_drag(hwnd);
        self.cancel_document_aux_contact();
        self.chrome_menu=None;self.chrome_visual=None;self.chrome_hover=None;
        self.hover_document_tabs(hwnd,None);
        self.overlay.dismiss_drawer();self.open_sheet(hwnd,Sheet::Page);
        self.browser.organizer=Some(Organizer{plan:Plan::new(count),source,session:self.session,grab:None,gap:None,rotate_menu:false,rotate_progress:0.0,rotate_frame:Instant::now(),menu_press:None,job:None,close_window_after_save:false,rotated:RefCell::new(HashMap::new())});
        let layout=Layout::new(hwnd,self.fullscreen.is_some());self.hide_search(hwnd);
        let grid=OrganizerLayout::new(&layout).grid;self.browser.page_scroll=(self.selected as usize/grid.cols)as i32*grid.cell_height;
        self.update_thumbnails(hwnd,&layout);repaint(hwnd);
    }
    pub(in crate::reader) fn tick_organizer_menu(&mut self, hwnd: HWND, layout: &Layout) -> bool {
        let Some(org) = &mut self.browser.organizer else { return false };
        let target = if org.rotate_menu { 1.0 } else { 0.0 };
        if org.rotate_progress == target { return false; }
        let now = Instant::now();
        let dt = now.duration_since(org.rotate_frame).as_secs_f32();
        org.rotate_frame = now;
        let delta = dt / ROTATE_MENU_TIME;
        org.rotate_progress = if org.rotate_menu { (org.rotate_progress + delta).min(1.0) }
            else { (org.rotate_progress - delta).max(0.0) };
        repaint_rect(hwnd, OrganizerLayout::new(layout).rotation_bounds(layout));
        true
    }
    pub(super) fn organizer_hover(&mut self,hwnd:HWND,point:Option<POINT>){
        let Some(org)=&self.browser.organizer else{return};
        if self.browser.hover==point{return}
        let old=std::mem::replace(&mut self.browser.hover,point);
        let layout=Layout::new(hwnd,self.fullscreen.is_some());let arrangement=OrganizerLayout::new(&layout);
        let hit=|p:POINT|->Option<RECT>{
            if org.rotate_menu {
                return arrangement.rotations(&layout).iter().find(|(_,r)|inside(*r,p)).map(|(_,r)|*r);
            }
            arrangement.buttons.iter().find(|(action,r)|controls_enabled(org,*action)&&inside(*r,p)).map(|(_,r)|*r)
        };
        let previous=old.and_then(hit);let next=point.and_then(hit);
        if previous!=next{for r in previous.into_iter().chain(next){repaint_rect(hwnd,r);}}
    }
    pub(super) fn organizer_scroll(&mut self,hwnd:HWND,layout:&Layout,scroll:i32){
        let Some(org)=&self.browser.organizer else{return};
        let grid=OrganizerLayout::new(layout).grid;let count=org.plan.pages.len();
        self.browser.page_scroll=scroll.clamp(0,max_scroll(grid.list,count.div_ceil(grid.cols)as i32*grid.cell_height));
        self.update_organizer_thumbnails(hwnd,layout);repaint(hwnd);
    }
    pub(super) fn update_organizer_thumbnails(&mut self,_hwnd:HWND,layout:&Layout){
        let Some(org)=&self.browser.organizer else{return};
        let grid=OrganizerLayout::new(layout).grid;
        let count=org.plan.pages.len();let max=max_scroll(grid.list,count.div_ceil(grid.cols)as i32*grid.cell_height);
        self.browser.page_scroll=self.browser.page_scroll.clamp(0,max);
        let visible=grid.visible(count,self.browser.page_scroll);
        let start=visible.start.saturating_sub(grid.cols);let end=(visible.end+grid.cols).min(count);
        let mut seen=HashSet::new();
        let pages=org.plan.pages[start..end].iter().filter_map(|p|origin_key(self,&p.origin)).filter(|k|seen.insert(*k)).collect();
        self.request_thumbnails(pages);
    }
    pub(super) fn organizer_cancel_contact(&mut self,id:u32){
        if let Some(org)=&mut self.browser.organizer {
            if org.grab.as_ref().is_some_and(|g|g.id==id){org.grab=None;org.gap=None;}
            if org.menu_press.is_some_and(|(contact,_)|contact==id){org.menu_press=None;}
        }
    }
    fn organizer_index(&self,grid:Grid,p:POINT)->Option<usize>{
        let org=self.browser.organizer.as_ref()?;if !inside(grid.list,p){return None}
        grid.visible(org.plan.pages.len(),self.browser.page_scroll).find(|i|inside(grid.cell(*i,self.browser.page_scroll),p))
    }
    pub(super) fn organizer_contact(&mut self,hwnd:HWND,msg:u32,id:u32,p:POINT)->bool{
        let layout=Layout::new(hwnd,self.fullscreen.is_some());
        // The editor owns the document surface, but the native window controls stay live.
        let caption_press=self.chrome_press.is_some_and(|(contact,_)|contact==id);
        let caption_down=msg==WM_POINTERDOWN && layout.strip.and_then(|strip|strip.hit(p))
            .is_some_and(|target|chrome::chrome_target_enabled(target,true));
        if caption_press||caption_down {
            return self.chrome_contact(hwnd,msg,id,p);
        }
        if self.organizer_busy(){return true}
        let arrangement=OrganizerLayout::new(&layout);let grid=arrangement.grid;
        let index=self.organizer_index(grid,p);
        let Some(org)=&mut self.browser.organizer else{return false};
        if org.grab.as_ref().is_some_and(|g|g.id!=id){return true}
        if !org.rotate_menu && org.rotate_progress > 0.0 && inside(arrangement.rotation_bounds(&layout),p) {return true}
        if org.rotate_menu {
            let visible = menu_reveal(arrangement.rotation_bounds(&layout),org.rotate_progress);
            let hit=arrangement.rotations(&layout).iter().find(|(_,r)|inside(*r,p)&&inside(visible,p)).map(|(a,_)|*a);
            match msg {
                WM_POINTERDOWN=>{org.menu_press=hit.map(|a|(id,a));if hit.is_none(){org.set_rotate_menu(false);self.animate(hwnd);repaint(hwnd);}},
                WM_POINTERUP=>{let pressed=org.menu_press.take();org.set_rotate_menu(false);self.animate(hwnd);repaint(hwnd);
                    if let Some((contact,a))=pressed&&contact==id&&hit==Some(a){self.organizer_action(hwnd,a);}},
                _=>{}
            }
            return true;
        }
        match msg{
            WM_POINTERDOWN=>{
                let height=org.plan.pages.len().div_ceil(grid.cols)as i32*grid.cell_height;
                let bar=scroll_bar(grid.list,height,self.browser.page_scroll,&layout).filter(|b|inside(b.track,p)).map(|b|(b,b.grab(p.y)));
                let drag=index.is_some_and(|i|inside(page_handle(grid.card(i,self.browser.page_scroll,&layout),&layout),p));
                if drag&&let Some(i)=index&&!org.plan.selected.contains(&org.plan.pages[i].id){org.plan.select(i,false,false);}
                org.grab=Some(Grab{id,origin:p,scroll:self.browser.page_scroll,drag,moved:bar.is_some(),bar,index});
                if let Some((b,o))=bar{self.organizer_scroll(hwnd,&layout,b.scroll(p.y,o).round()as i32);}
            },
            WM_POINTERUPDATE=>{
                let Some(g)=org.grab.as_mut()else{return true};
                let delta=(p.y-g.origin.y).abs().max((p.x-g.origin.x).abs());
                if let Some((bar,offset))=g.bar{self.organizer_scroll(hwnd,&layout,bar.scroll(p.y,offset).round()as i32);}
                else if g.drag && (g.moved||delta>=layout.px(5)){
                    g.moved=true;
                    let scroll=self.browser.page_scroll;
                    org.gap=index.map(|i|if p.x>(grid.cell(i,scroll).left+grid.cell(i,scroll).right)/2{i+1}else{i})
                        .or_else(||inside(grid.list,p).then_some(org.plan.pages.len()));
                    let scroll=if p.y<grid.list.top+layout.px(28){scroll-layout.px(18)}
                        else if p.y>grid.list.bottom-layout.px(28){scroll+layout.px(18)}else{scroll};
                    self.organizer_scroll(hwnd,&layout,scroll);
                }else if inside(grid.list,g.origin)&&(g.moved||delta>=layout.px(5)){
                    g.moved=true;let scroll=g.scroll.saturating_sub(p.y-g.origin.y);self.organizer_scroll(hwnd,&layout,scroll);
                }
            },
            WM_POINTERUP=>{
                let Some(g)=org.grab.take()else{return true};
                if g.drag&&g.moved{
                    if let Some(gap)=org.gap.take(){if inside(grid.list,p){org.plan.move_selected(gap);}}
                }else if !g.moved{
                    if let Some(a)=arrangement.hit(p)&&arrangement.hit(g.origin)==Some(a){self.organizer_action(hwnd,a);return true}
                    if let Some(i)=index&&g.index==Some(i)&&!g.drag{
                        let check=page_check(grid.card(i,self.browser.page_scroll,&layout),&layout);
                        let toggle=inside(check,p)||unsafe{GetKeyState(VK_CONTROL.0.into())}<0;
                        let range=unsafe{GetKeyState(0x10)}<0;org.plan.select(i,toggle,range);
                    }
                }
                self.update_organizer_thumbnails(hwnd,&layout);repaint(hwnd);
            },
            _=>{}
        }true
    }
    fn organizer_action(&mut self,hwnd:HWND,action:Action){
        let Some(org)=&mut self.browser.organizer else{return};if !controls_enabled(org,action){return}
        match action{
            Action::Add=>post(hwnd,ADD),
            Action::Rotate=>{org.set_rotate_menu(!org.rotate_menu);self.animate(hwnd);repaint(hwnd);return},
            Action::Left=>{org.rotate_menu=false;org.plan.rotate(-90)},Action::Right=>{org.rotate_menu=false;org.plan.rotate(90)},
            Action::Duplicate=>org.plan.duplicate(),Action::Delete=>{org.plan.delete();},
            Action::Undo=>org.plan.undo(),Action::Redo=>org.plan.redo(),
            Action::Apply=>{post(hwnd,APPLY);return},
            Action::Cancel=>{self.request_organizer_exit(hwnd,false);return},
        }
        self.update_organizer_thumbnails(hwnd,&Layout::new(hwnd,self.fullscreen.is_some()));repaint(hwnd);
    }
    pub(in crate::reader) fn request_organizer_exit(&mut self,hwnd:HWND,window:bool){
        if self.organizer_busy(){self.notify(hwnd,tr!("Attendi il completamento dell’operazione.","Wait for the operation to finish.").into());return}
        let _=unsafe{PostMessageW(Some(hwnd),EXIT,WPARAM(window as usize),LPARAM(0))};
    }
    pub(in crate::reader) fn organizer_key(&mut self,hwnd:HWND,key:usize){
        if self.organizer_busy(){return}
        if let Some(org)=&mut self.browser.organizer&&org.rotate_menu{
            if key==0x1b{org.set_rotate_menu(false);self.animate(hwnd);repaint(hwnd);}return;
        }
        let ctrl=unsafe{GetKeyState(VK_CONTROL.0.into())}<0;let shift=unsafe{GetKeyState(0x10)}<0;
        match key{
            0x1b=>self.organizer_action(hwnd,Action::Cancel),0x2e=>self.organizer_action(hwnd,Action::Delete),
            0x5a if ctrl=>self.organizer_action(hwnd,if shift{Action::Redo}else{Action::Undo}),
            0x59 if ctrl=>self.organizer_action(hwnd,Action::Redo),
            0x53 if ctrl=>self.organizer_action(hwnd,Action::Apply),
            0x41 if ctrl=>{if let Some(o)=&mut self.browser.organizer{o.plan.select_all()}repaint(hwnd)},
            0x26|0x28|0x21|0x22=>{
                let l=Layout::new(hwnd,self.fullscreen.is_some());let g=OrganizerLayout::new(&l).grid;
                let d=match key{0x26=>-l.px(54),0x28=>l.px(54),0x21=>g.list.top-g.list.bottom,_=>g.list.bottom-g.list.top};
                self.organizer_scroll(hwnd,&l,self.browser.page_scroll.saturating_add(d));
            },_=>{}
        }
    }
    pub(super) fn draw_organizer(&self,dc:HDC,layout:&Layout,damage:RECT){
        let Some(org)=&self.browser.organizer else{return};let a=OrganizerLayout::new(layout);let grid=a.grid;let px=|n|layout.px(n);
        if damage.top<grid.list.top{
            text_left_style(dc,a.title,tr!("Organizza pagine","Organize pages"),TEXT,px(23),TextStyle::Medium);
            for (action,bounds) in &a.buttons{
                let enabled=controls_enabled(org,*action);
                let primary=*action==Action::Apply&&org.plan.changed()&&enabled;
                let color=if primary{BACKGROUND}else if enabled{TEXT}else{DISABLED_TEXT};
                let active=*action==Action::Rotate&&org.rotate_menu;
                let hot=enabled&&self.browser.hover.is_some_and(|p|inside(*bounds,p));
                let background=if primary {if hot{blend_color(ACCENT,TEXT,25)}else{ACCENT}}
                    else if enabled {if hot||active{blend_color(SURFACE,ACCENT,24)}else{SURFACE}}else{PANEL};
                rounded(dc,*bounds,background,px(19));
                // On narrow windows, direction labels remain legible as concise 90° labels.
                let label=if matches!(*action,Action::Cancel|Action::Undo|Action::Redo){""}else{action.label()};
                let icon_only=label.is_empty()||bounds.right-bounds.left<px(90);
                let icon_bounds=if icon_only{*bounds}else{RECT{right:bounds.left+px(33),..*bounds}};
                icons::draw(dc,action.glyph(),icon_bounds,px(20)as f32,color);
                if !icon_only{text_left(dc,RECT{left:icon_bounds.right,right:bounds.right-px(if *action==Action::Rotate{24}else{4}),..*bounds},label,color,px(13));}
                if *action==Action::Rotate{icons::draw(dc,Glyph::ChevronDown,RECT{left:bounds.right-px(22),..*bounds},px(14)as f32,color);}
            }
            if let Some(divider)=a.history_divider {fill(dc,divider,MENU_BORDER);}
            text_left_style(dc,a.hint,tr!("Applica le modifiche o esci per tornare alla lettura.","Apply changes or exit to return to reading."),ACCENT,px(12),TextStyle::Italic);
            let name=org.source.path.file_stem().unwrap_or_default().to_string_lossy();
            let count=org.plan.pages.len();let selected=org.plan.selected.len();
            if org.job.is_some(){
                text_left(dc,a.summary,tr!("Elaborazione del PDF…","Processing PDF…"),MUTED,px(13));
            }else{
                let compact = a.summary.right-a.summary.left < px(440);
                let counts = page_summary(count, selected, compact, crate::language::english());
                if !compact {
                    let split=a.summary.right-px(225);
                    text_left(dc,RECT{right:split-px(8),..a.summary},&name,MUTED,px(14));
                    text(dc,RECT{left:split,..a.summary},&counts,MUTED,px(13));
                }else{
                    let mid=(a.summary.top+a.summary.bottom)/2;
                    text_left(dc,RECT{bottom:mid,..a.summary},&name,MUTED,px(13));
                    text_left(dc,RECT{top:mid,..a.summary},&counts,MUTED,px(12));
                }
            }
        }
        let count=org.plan.pages.len();let scroll=self.browser.page_scroll;
        with_clip(dc,grid.list,||{
            for i in grid.visible(count,scroll){
                let card=grid.card(i,scroll,layout);if intersect(card,damage).is_none(){continue}
                let p=&org.plan.pages[i];let selected=org.plan.selected.contains(&p.id);
                let ink=draw_page_card(dc,card,layout,selected,false);
                let preview=RECT{left:card.left+px(11),right:card.right-px(11),top:card.top+px(10),bottom:card.bottom-px(34)};
                if let Some(key)=origin_key(self,&p.origin)&&let Some(frame)=self.browser.previews.get(&key).and_then(Option::as_ref){
                    if p.turn==0{draw_bitmap(dc,fit(frame,preview),frame);}
                    else{
                        let mut cache=org.rotated.borrow_mut();
                        if cache.len()>48{cache.clear()}
                        let rotated=cache.entry((key,p.turn)).or_insert_with(||Arc::new(turn_frame(frame,p.turn)));
                        draw_bitmap(dc,fit(rotated,preview),rotated);
                    }
                }else{
                    // Newly imported pages are marked with their actual source and page number,
                    // not an unrelated raster. Their full native thumbnail appears after publication.
                    let (w,h)=if p.turn%180==0{(595,842)}else{(842,595)};
                    let size=(preview.right-preview.left).max(1).min(((preview.bottom-preview.top)as i64*w/h)as i32);
                    let height=size*h as i32/w as i32;
                    let paper=rect((preview.left+preview.right-size)/2,(preview.top+preview.bottom-height)/2,size,height);
                    fill(dc,paper,COLORREF(0x00ffffff));
                    let label=match &p.origin{
                        Origin::Blank=>tr!("Pagina vuota","Blank page").into(),
                        Origin::Original(n)=>trf!("Pagina {}","Page {}",n+1),
                        Origin::Imported(s,n)=>trf!("{} · {}", "{} · {}",s.path.file_stem().unwrap_or_default().to_string_lossy(),n+1),
                    };
                    text(dc,paper,&label,COLORREF(0x00303030),px(13));
                }
                let check=page_check(card,layout);rounded(dc,check,if selected{ACCENT}else{SURFACE},px(7));
                if selected{icons::draw(dc,Glyph::Check,check,px(17)as f32,BACKGROUND)}
                let handle=page_handle(card,layout);icons::draw(dc,Glyph::Move,handle,px(18)as f32,if selected{TEXT}else{MUTED});
                text(dc,RECT{top:preview.bottom,..card},&(i+1).to_string(),ink,px(15));
            }
            if let Some(gap)=org.gap{
                let cell=grid.cell(gap.min(count.saturating_sub(1)),scroll);
                let x=if gap==count{cell.right-px(2)}else{cell.left+px(2)};
                fill(dc,rect(x-px(2),cell.top+px(5),px(4),grid.cell_height-px(10)),ACCENT);
            }
        });
        if let Some(bar)=scroll_bar(grid.list,count.div_ceil(grid.cols)as i32*grid.cell_height,scroll,layout){draw_scrollbar(dc,bar,layout.scale);}
        if org.rotate_progress > 0.0 {
            let bounds=a.rotation_bounds(layout);
            let visible=menu_reveal(bounds,org.rotate_progress);
            if let Some(clip)=intersect(visible,damage) { with_clip(dc,clip,||{
            let items=a.rotations(layout);let area=RECT{bottom:items[1].1.bottom,..items[0].1};
            rounded(dc,bounds,BACKGROUND,px(10));
            rounded(dc,area,SURFACE,px(9));
            for (action,bounds) in items {
                if org.menu_press.is_some_and(|(_,a)|a==action)||self.browser.hover.is_some_and(|p|inside(bounds,p)){rounded(dc,bounds,blend_color(SURFACE,ACCENT,20),px(8));}
                let icon=RECT{right:bounds.left+px(38),..bounds};icons::draw(dc,action.glyph(),icon,px(21)as f32,TEXT);
                text_left(dc,RECT{left:icon.right,right:bounds.right-px(6),..bounds},action.label(),TEXT,px(14));
            }
            fill(dc,rect(area.left+px(7),items[0].1.bottom,area.right-area.left-px(14),px(1)),PANEL);
            });}
        }
    }
    fn start_import(&mut self,hwnd:HWND,path:PathBuf){
        let Some(org)=&mut self.browser.organizer else{return};if org.job.is_some(){return}
        if same_path(&path,&org.source.path){self.notify(hwnd,tr!("Per copiare pagine dello stesso PDF usa Duplica.","To copy pages in the same PDF, use Duplicate.").into());return}
        let(tx,rx)=mpsc::channel();let hwnd_address=hwnd.0 as isize;
        match std::thread::Builder::new().name("organizer-import".into()).spawn(move||{
            let result=std::panic::catch_unwind(||page_structure::import_source(&path).map(|(s,n)|JobResult::Imported(s,n)).map_err(|e|e.to_string()))
                .unwrap_or_else(|_|Err(tr!("PDF non elaborabile.","The PDF could not be processed.").into()));
            if tx.send(result).is_ok(){post(HWND(hwnd_address as _),RESULT)}
        }){
            Ok(_)=>{org.job=Some(rx);repaint(hwnd)},Err(e)=>self.notify(hwnd,e.to_string())
        }
    }
    fn apply_structure(&mut self,hwnd:HWND,close_window:bool){
        let Some(org)=&self.browser.organizer else{return};if org.job.is_some()||org.session!=self.session{return}
        if !org.plan.changed(){self.close_drawer(hwnd);if close_window{post(hwnd,WM_CLOSE);}return}
        let source=org.source.clone();let plan=org.plan.clone();let index=plan.position(self.selected);
        if let Err(error)=self.structure_guard(&source){self.notify(hwnd,error);return}
        let Some(store)=self.store.clone()else{return};if !self.save_ink(hwnd){return}
        let barrier=match self.saver.as_ref().map(Saver::barrier).transpose(){
            Ok(barrier)=>barrier,Err(error)=>{self.notify(hwnd,error.to_string());return}
        };
        let (tx,rx)=mpsc::channel();let hwnd_address=hwnd.0 as isize;let source_path=source.path.clone();
        let result=std::thread::Builder::new().name("organizer-save".into()).spawn(move||{
            let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
                Saver::wait_for_barrier(barrier).map_err(|e|e.to_string())?;
                page_structure::save_structure(&source,&store,&plan,&HashMap::new())
                    .map(|_|JobResult::Saved{source:source_path,index}).map_err(|e|e.to_string())
            }))
                .unwrap_or_else(|_|Err(tr!("Salvataggio interrotto.","Saving was interrupted.").into()));
            if tx.send(result).is_ok(){post(HWND(hwnd_address as _),RESULT)}
        });
        match result{Ok(_)=>{if let Some(org)=&mut self.browser.organizer{org.job=Some(rx);org.close_window_after_save=close_window;}self.original_export=true;repaint(hwnd)},Err(e)=>self.notify(hwnd,e.to_string())}
    }
    pub(in crate::reader) fn receive_organizer(&mut self,hwnd:HWND){
        let Some(org)=&mut self.browser.organizer else{return};let Some(rx)=&org.job else{return};
        let result=match rx.try_recv(){Ok(r)=>r,Err(mpsc::TryRecvError::Empty)=>return,Err(_)=>Err(tr!("Operazione interrotta.","The operation stopped.").into())};
        org.job=None;self.original_export=false;
        let close_window=std::mem::take(&mut org.close_window_after_save);
        match result{
            Ok(JobResult::Imported(source,count))=>{
                if count==0||org.plan.pages.len().saturating_add(count as usize)>60_000{
                    self.notify(hwnd,tr!("Numero di pagine non valido.","Invalid page count.").into());
                }else{org.plan.insert((0..count).map(|n|Origin::Imported(source.clone(),n)));}
                self.update_organizer_thumbnails(hwnd,&Layout::new(hwnd,self.fullscreen.is_some()));
            },
            Ok(JobResult::Saved{source,index})=>{
                self.cleared_draft(&source);self.forget_published_pdfs(std::slice::from_ref(&source));
                let entries=self.scores.iter().map(|score|score.entry.clone()).collect();
                self.close_drawer(hwnd);self.reload_entries(hwnd,entries,index);
                self.notify(hwnd,tr!("Pagine organizzate e PDF salvato.","Pages organized and PDF saved.").into());
                if close_window{post(hwnd,WM_CLOSE);}
            },
            Err(error)=>{
                self.export_report=Some(error);
                post(hwnd,SHOW_EXPORT_REPORT);
            }
        }repaint(hwnd)
    }
}
pub(crate) fn add_dialog(hwnd:HWND,state:&RefCell<Reader>){
    if !state.borrow().organizer_open()||state.borrow().organizer_busy(){return}
    match crate::dialog::add_pages_choice(hwnd) {
        Ok(crate::dialog::AddPagesChoice::Blank) => {
            let mut app=state.borrow_mut();if let Some(o)=&mut app.browser.organizer{o.plan.insert([Origin::Blank]);}
            let layout=Layout::new(hwnd,app.fullscreen.is_some());app.update_organizer_thumbnails(hwnd,&layout);repaint(hwnd)
        },
        Ok(crate::dialog::AddPagesChoice::Import) => import_dialog(hwnd,state),
        Ok(crate::dialog::AddPagesChoice::Cancel) => {},
        Err(e) => state.borrow_mut().notify(hwnd,e.to_string()),
    }
}
pub(crate) fn import_dialog(hwnd:HWND,state:&RefCell<Reader>){
    if !state.borrow().organizer_open()||state.borrow().organizer_busy(){return}
    match choose_files(hwnd,false){
        Ok(mut files)=>if let Some(path)=files.pop(){state.borrow_mut().start_import(hwnd,path)},
        Err(e)=>state.borrow_mut().notify(hwnd,e.to_string())
    }
}
pub(crate) fn apply_dialog(hwnd:HWND,state:&RefCell<Reader>){
    let changed={let app=state.borrow();let Some(o)=&app.browser.organizer else{return};if o.job.is_some(){return}o.plan.changed()};
    if changed {
        match crate::dialog::confirm_page_structure(hwnd) {
            Ok(true) => {},
            Ok(false) => return,
            Err(e) => {state.borrow_mut().notify(hwnd,e.to_string());return},
        }
    }
    state.borrow_mut().apply_structure(hwnd,false)
}
pub(crate) fn exit_dialog(hwnd:HWND,state:&RefCell<Reader>,window:bool){
    let changed={let app=state.borrow();let Some(o)=&app.browser.organizer else{return};if o.job.is_some(){return}o.plan.changed()};
    use crate::dialog::PageStructureExit as Choice;
    let choice=if changed{crate::dialog::page_structure_exit(hwnd)}else{Ok(Choice::Discard)};
    match choice{
        Ok(Choice::Save)=>state.borrow_mut().apply_structure(hwnd,window),
        Ok(Choice::Discard)=>{state.borrow_mut().close_drawer(hwnd);if window{post(hwnd,WM_CLOSE);}},
        Ok(Choice::Cancel)=>{},
        Err(e)=>state.borrow_mut().notify(hwnd,e.to_string()),
    }
}
#[cfg(test)]mod tests{
    use super::*;
    #[test]
    fn page_summary_agrees_with_each_count_in_both_layouts() {
        assert_eq!(page_summary(1, 1, false, false), "1 pagina  ·  1 selezionata");
        assert_eq!(page_summary(3, 1, false, false), "3 pagine  ·  1 selezionata");
        assert_eq!(page_summary(3, 0, false, false), "3 pagine  ·  0 selezionate");
        assert_eq!(page_summary(1, 0, false, true), "1 page  ·  0 selected");
        assert_eq!(page_summary(3, 2, false, true), "3 pages  ·  2 selected");
        assert_eq!(page_summary(1, 1, true, true), "1 page · 1 sel.");
        assert_eq!(page_summary(1, 1, true, false), "1 pagina · 1 sel.");
    }

    #[test]
    fn lost_organizer_completion_releases_job_without_input() {
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw organizer completion test"),
            WS_POPUP, 0, 0, 320, 400, None, None, None, None,
        ) }.unwrap();
        let source = ScoreFile::open(&std::env::current_exe().unwrap()).unwrap().0;
        let (done, job) = mpsc::channel();
        done.send(Err("synthetic organizer result".to_owned())).unwrap();
        let mut app = Reader { original_export: true, ..Reader::default() };
        app.overlay.open(Sheet::Page);
        app.browser.organizer = Some(Organizer { plan:Plan::new(1), source, session:0, grab:None, gap:None,
            rotate_menu:false, rotate_progress:0.0, rotate_frame:Instant::now(), menu_press:None,
            job:Some(job), close_window_after_save:false, rotated:RefCell::new(HashMap::new()) });
        let state = RefCell::new(app);
        struct HiddenWindow(HWND);
        impl Drop for HiddenWindow {
            fn drop(&mut self) {
                crate::reader::COMPLETION_RETRIES.with(|pending| { pending.borrow_mut().remove(&(self.0.0 as isize)); });
                unsafe {
                    let _ = KillTimer(Some(self.0), crate::reader::RENDER_RECOVERY_TIMER);
                    SetWindowLongPtrW(self.0, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let _window = HiddenWindow(hwnd);
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const state) as isize); }
        {
            let _held = state.borrow_mut();
            unsafe { crate::reader::window_proc(hwnd, RESULT, WPARAM(0), LPARAM(0)); }
        }
        assert!(state.borrow().organizer_busy());
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut message = MSG::default();
        while state.borrow().organizer_busy() && Instant::now() < deadline {
            if unsafe { PeekMessageW(&mut message, Some(hwnd), WM_TIMER, WM_TIMER, PM_REMOVE) }.as_bool() {
                unsafe { crate::reader::window_proc(hwnd, message.message, message.wParam, message.lParam); }
            } else { std::thread::sleep(Duration::from_millis(2)); }
        }
        assert!(!state.borrow().organizer_busy() && !state.borrow().original_export);
        assert!(state.borrow().export_report.as_deref().unwrap().contains("synthetic organizer result"));
    }
    #[test]
    fn organizer_routes_window_controls_and_blocks_document_menus() {
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw organizer input test"),
            WS_POPUP, 0, 0, 1000, 620, None, None, None, None,
        ) }.unwrap();
        struct HiddenWindow(HWND);
        impl Drop for HiddenWindow {
            fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.0); } }
        }
        let _window=HiddenWindow(hwnd);
        let source=ScoreFile::open(&std::env::current_exe().unwrap()).unwrap().0;
        let mut reader=Reader{total:4,..Reader::default()};
        reader.overlay.open(Sheet::Page);
        reader.workspace.tabs=vec![sessions::document(vec![ScoreEntry::Whole(source.path.clone())],false)];
        reader.browser.organizer=Some(Organizer{plan:Plan::new(4),source,session:0,grab:None,gap:None,rotate_menu:false,
            rotate_progress:0.0,rotate_frame:Instant::now(),menu_press:None,job:None,close_window_after_save:false,rotated:RefCell::new(HashMap::new())});
        let strip=Layout::new(hwnd,false).strip.unwrap();
        let top=strip.rect.bottom/2;
        let lp=|x:i32| LPARAM(((top as u16 as usize)<<16|x as u16 as usize)as isize);
        let click=|reader:&mut Reader,x:i32|{
            reader.handle(hwnd,WM_LBUTTONDOWN,WPARAM(0),lp(x));
            reader.handle(hwnd,WM_LBUTTONUP,WPARAM(0),lp(x));
        };
        let mut queued=MSG::default();
        for (x,expected) in [(strip.rect.right-strip.document_px(21),SC_CLOSE),(strip.rect.right-strip.document_px(64),SC_MAXIMIZE),(strip.rect.right-strip.document_px(107),SC_MINIMIZE)] {
            click(&mut reader,x);
            assert!(unsafe{PeekMessageW(&mut queued,Some(hwnd),WM_SYSCOMMAND,WM_SYSCOMMAND,PM_REMOVE)}.as_bool());
            assert_eq!(queued.wParam.0,expected as usize);
        }
        click(&mut reader,30);
        assert!(reader.chrome_menu.is_none());
        assert!(reader.organizer_open());
        reader.handle(hwnd,WM_CLOSE,WPARAM(0),LPARAM(0));
        assert!(unsafe{PeekMessageW(&mut queued,Some(hwnd),EXIT,EXIT,PM_REMOVE)}.as_bool());
        assert_eq!(queued.wParam.0,1);
        assert!(reader.organizer_open()); // Do not discard before asking the user.
        reader.organizer_action(hwnd,Action::Cancel);
        assert!(unsafe{PeekMessageW(&mut queued,Some(hwnd),EXIT,EXIT,PM_REMOVE)}.as_bool());
        assert_eq!(queued.wParam.0,0);
        assert!(reader.organizer_open());
    }
    #[test]fn organizer_turn_thumbnail_matches_clockwise_orientation(){
        let frame=Frame{width:2,height:1,pixels:vec![1,0,0,255,2,0,0,255]};
        let turned=turn_frame(&frame,90);assert_eq!((turned.width,turned.height),(1,2));assert_eq!(turned.pixels,frame.pixels);
        let turned=turn_frame(&frame,270);assert_eq!(&turned.pixels[..4],&frame.pixels[4..]);
    }
    #[test]fn organizer_rotation_reveal_is_bounded_and_monotonic(){
        let bounds=rect(30,40,220,86);
        assert_eq!(menu_reveal(bounds,0.0).bottom,bounds.top);
        assert_eq!(menu_reveal(bounds,1.0),bounds);
        let mid=menu_reveal(bounds,0.5);
        assert!(mid.bottom>bounds.top && mid.bottom<bounds.bottom);
        assert!(menu_reveal(bounds,0.75).bottom>=mid.bottom);
        assert_eq!(menu_reveal(bounds,2.0),bounds);
    }
    #[test]
    #[ignore="manual native UI preview"]
    fn render_page_editor_preview(){
        let folder=PathBuf::from(std::env::var_os("SCOREDRAW_QA_PREVIEW_DIR").expect("preview folder"));
        crate::language::apply(crate::language::LanguagePreference::English);
        let fixture=crate::reader::qa_english_pdf(&folder);
        let _lock=crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
        let engine=crate::pdf::open_engine().unwrap();
        let score=crate::pdf::Score::open(&engine,&fixture,0).unwrap();
        let source=score.source.clone();
        assert_eq!(score.count,4);
        let frame=Arc::new(score.render_page(0,180,240).unwrap());
        let key=PageKey{session:1,index:0,width:300,height:380};
        let mut reader=Reader{session:1,total:4,visible:Some((key,frame.clone())),
            scores:vec![ScoreInfo{title:"Concert program".into(),source:Some(source.clone()),retained:None,
                first_page:0,count:4,pdf_start:0,pdf_count:4,entry:ScoreEntry::new(fixture.clone(),None)}],
            ..Reader::default()};
        reader.workspace.tabs=vec![sessions::document(vec![ScoreEntry::Whole(fixture)],false)];
        for n in 0..4{reader.browser.previews.insert(reader.grid_key(n),Some(Arc::new(score.render_page(n,180,240).unwrap())));}
        assert!(reader.can_organize_pages());
        for width in [460,1000] {
            let area=rect(0,0,width,560);let layout=Layout{client:area,viewport:area,strip:None,scale:1.0,dpi:1.0};
            crate::reader::render_qa_preview(&folder.join(format!("navigator-{width}.bmp")),width,560,
                |dc|reader.draw_page_grid(dc,&layout,area));
        }
        let mut plan=Plan::new(4);plan.select(0,false,false);plan.rotate(90);
        reader.browser.organizer=Some(Organizer{plan,source,session:1,grab:None,gap:None,rotate_menu:false,
            rotate_progress:0.0,rotate_frame:Instant::now(),menu_press:None,job:None,close_window_after_save:false,rotated:RefCell::new(HashMap::new())});
        for width in [460,1000] {
            let area=rect(0,0,width,560);let layout=Layout{client:area,viewport:area,strip:None,scale:1.0,dpi:1.0};
            crate::reader::render_qa_preview(&folder.join(format!("organizer-{width}.bmp")),width,560,
                |dc|reader.draw_organizer(dc,&layout,area));
            let strip=chrome::Strip::new(area,1.0);
            let viewport=RECT{top:strip.rect.bottom,..area};
            let layout=Layout{client:area,viewport,strip:Some(strip),scale:1.0,dpi:1.0};
            crate::reader::render_qa_preview(&folder.join(format!("organizer-chrome-{width}.bmp")),width,560,|dc|{
                fill(dc,area,BACKGROUND);
                reader.draw_organizer(dc,&layout,area);
                strip.draw(dc,"",None,None,false,true);
                reader.draw_documents(dc,strip);
            });
        }
    }
    #[test]fn organizer_toolbar_wraps_without_overlap(){
        for scale in [1.0,1.25,1.5,2.0]{for width in [340.0,410.0,530.0,600.0,740.0,1000.0]{
            let viewport=rect(0,0,(width*scale)as i32,(850.0*scale)as i32);
            let l=Layout{client:viewport,viewport,strip:None,scale,dpi:scale};
            let a=OrganizerLayout::new(&l);
            assert!(a.title.right>a.title.left&&a.summary.right>a.summary.left);
            assert!(a.hint.top>=a.summary.bottom&&a.hint.bottom<a.grid.list.top);
            let undo=a.buttons.iter().find(|(action,_)|*action==Action::Undo).unwrap().1;
            let redo=a.buttons.iter().find(|(action,_)|*action==Action::Redo).unwrap().1;
            let last_edit=a.buttons.iter().filter(|(action,_)|matches!(action,Action::Add|Action::Rotate|Action::Duplicate|Action::Delete))
                .map(|(_,r)|r.right).max().unwrap();
            let divider=a.history_divider.unwrap();
            assert!(undo.right-undo.left==l.px(40)&&redo.right-redo.left==l.px(40));
            assert!(last_edit<divider.left && divider.right<undo.left&&undo.left-last_edit<=l.px(21));
            assert!(undo.top==redo.top||undo.left==redo.left);
            for(i,(_,r))in a.buttons.iter().enumerate(){
                assert!(r.left>=0&&r.right<=viewport.right&&r.bottom<a.grid.list.top);
                assert!(intersect(*r,a.hint).is_none());
                assert!(intersect(*r,a.title).is_none()&&intersect(*r,a.summary).is_none(),"overlap at {width} {scale}");
                for(_,q)in a.buttons.iter().skip(i+1){assert!(intersect(*r,*q).is_none(),"button overlap {width} {scale}");}
            }
        }}

    }
}
