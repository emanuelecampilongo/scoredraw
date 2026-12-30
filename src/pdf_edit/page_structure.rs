use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Origin { Original(u32), Blank, Imported(ScoreFile,u32) }
#[derive(Clone,Debug,PartialEq,Eq)]
pub(crate) struct Page { pub id:u64, pub origin:Origin, pub turn:i64 }
#[derive(Clone,Debug)]
pub(crate) struct Plan {
    pub pages:Vec<Page>, pub selected:HashSet<u64>, pub anchor:Option<u64>,
    initial:Vec<Page>, undo:Vec<Vec<Page>>, redo:Vec<Vec<Page>>, next:u64,
}
impl Plan {
    pub fn new(count:u32)->Self {
        let pages:Vec<_>=(0..count).map(|p|Page{id:u64::from(p),origin:Origin::Original(p),turn:0}).collect();
        Self{initial:pages.clone(),pages,selected:HashSet::new(),anchor:None,undo:Vec::new(),redo:Vec::new(),next:u64::from(count)}
    }
    pub fn changed(&self)->bool { self.pages!=self.initial }
    pub fn can_undo(&self)->bool { !self.undo.is_empty() }
    pub fn can_redo(&self)->bool { !self.redo.is_empty() }
    fn checkpoint(&mut self) { self.undo.push(self.pages.clone()); if self.undo.len()>40{self.undo.remove(0);} self.redo.clear(); }
    fn trim_selection(&mut self) {
        self.selected.retain(|id|self.pages.iter().any(|p|p.id==*id));
        if self.anchor.is_some_and(|id|!self.pages.iter().any(|p|p.id==id)){self.anchor=None;}
    }
    pub fn undo(&mut self){if let Some(p)=self.undo.pop(){self.redo.push(std::mem::replace(&mut self.pages,p));self.trim_selection();}}
    pub fn redo(&mut self){if let Some(p)=self.redo.pop(){self.undo.push(std::mem::replace(&mut self.pages,p));self.trim_selection();}}
    pub fn select(&mut self,index:usize,toggle:bool,range:bool){
        let Some(p)=self.pages.get(index) else{return};let id=p.id;
        if range&&let Some(a)=self.anchor.and_then(|id|self.pages.iter().position(|p|p.id==id)){
            if !toggle{self.selected.clear()}self.selected.extend(self.pages[a.min(index)..=a.max(index)].iter().map(|p|p.id));return;
        }
        if !toggle{self.selected.clear()}if !self.selected.insert(id)&&toggle{self.selected.remove(&id);} self.anchor=Some(id);
    }
    pub fn select_all(&mut self){self.selected.extend(self.pages.iter().map(|p|p.id));}
    pub fn rotate(&mut self,delta:i64){if self.selected.is_empty(){return}self.checkpoint();for p in &mut self.pages{if self.selected.contains(&p.id){p.turn=(p.turn+delta).rem_euclid(360);}}}
    pub fn delete(&mut self)->bool{
        if self.selected.is_empty()||self.selected.len()>=self.pages.len(){return false}
        self.checkpoint();self.pages.retain(|p|!self.selected.contains(&p.id));self.selected.clear();self.anchor=None;true
    }
    fn insertion(&self)->usize{self.pages.iter().rposition(|p|self.selected.contains(&p.id)).map_or(self.pages.len(),|i|i+1)}
    pub fn insert(&mut self,origins:impl IntoIterator<Item=Origin>){
        let origins:Vec<_>=origins.into_iter().collect();if origins.is_empty()||self.pages.len().saturating_add(origins.len())>60_000{return}
        self.checkpoint();let at=self.insertion();let mut pages=Vec::new();
        for origin in origins{pages.push(Page{id:self.next,origin,turn:0});self.next+=1;}
        self.selected=pages.iter().map(|p|p.id).collect();self.anchor=pages.first().map(|p|p.id);self.pages.splice(at..at,pages);
    }
    pub fn duplicate(&mut self){
        let mut pages:Vec<_>=self.pages.iter().filter(|p|self.selected.contains(&p.id)).cloned().collect();
        if pages.is_empty()||self.pages.len().saturating_add(pages.len())>60_000{return}
        self.checkpoint();let at=self.insertion();for p in &mut pages{p.id=self.next;self.next+=1;}
        self.selected=pages.iter().map(|p|p.id).collect();self.anchor=pages.first().map(|p|p.id);self.pages.splice(at..at,pages);
    }
    pub fn move_selected(&mut self,gap:usize){
        let gap=gap.min(self.pages.len());let target=self.pages[..gap].iter().filter(|p|!self.selected.contains(&p.id)).count();
        let mut moved:Vec<_>=self.pages.iter().filter(|p|!self.selected.contains(&p.id)).cloned().collect();
        moved.splice(target..target,self.pages.iter().filter(|p|self.selected.contains(&p.id)).cloned());
        if moved!=self.pages{self.checkpoint();self.pages=moved;}
    }
    pub fn position(&self,old:u32)->u32{
        self.pages.iter().position(|p|p.id==u64::from(old)&&p.origin==Origin::Original(old))
            .or_else(||self.pages.iter().position(|p|p.origin==Origin::Original(old)))
            .unwrap_or((old as usize).min(self.pages.len().saturating_sub(1))) as u32
    }
}
fn unsupported()->Box<dyn std::error::Error>{
    tr!("Questo PDF contiene strutture o collegamenti non riorganizzabili in sicurezza. Il PDF non è stato modificato.",
    "This PDF contains structures or links we cannot safely reorganize. The PDF has not been changed.").into()
}
fn guard(doc:&Document,imported:bool)->EditResult<()>{
    check_writable(doc)?;let c=doc.catalog()?;
    if [b"StructTreeRoot".as_slice(),b"AcroForm",b"PageLabels",b"Threads",b"OCProperties"].iter().any(|k|c.has(k)){return Err(unsupported());}
    if imported&&[b"Names".as_slice(),b"Dests",b"Outlines",b"OpenAction",b"AA"].iter().any(|k|c.has(k)){return Err(unsupported());}
    // Shared annotation objects and dangling form widgets cannot be reparented safely.
    let mut identities=HashSet::new();
    for id in doc.get_pages().values().copied(){for annotation in annotation_refs(doc,id)?{
        if let Ok(oid)=annotation.as_reference()&&!identities.insert(oid){return Err(unsupported())}
        let d=resolve(doc,&annotation).ok_or_else(unsupported)?.as_dict()?;
        if d.has(b"StructParent")||d.get(b"Subtype").and_then(Object::as_name).is_ok_and(|s|s==b"Widget"){return Err(unsupported())}
        if let Ok(page)=d.get(b"P").and_then(Object::as_reference)&&page!=id{return Err(unsupported())}
    }}
    Ok(())
}
pub(crate) fn import_source(path:&Path)->EditResult<(ScoreFile,u32)>{
    let source=data::RetainedPdf::open(path)?;let doc=Document::load_from(source.reader())?;guard(&doc,true)?;source.verify()?;
    Ok((source.source,doc.get_pages().len().try_into()?))
}
fn page_dict(doc:&Document,id:ObjectId)->EditResult<Dictionary>{
    let mut d=doc.get_dictionary(id)?.clone();
    for key in [b"Resources".as_slice(),b"MediaBox",b"CropBox",b"Rotate"]{
        if !d.has(key)&&let Some(v)=inherited(doc,id,key){d.set(key.to_vec(),v.clone());}
    }
    d.remove(b"Parent");if !d.has(b"MediaBox")||d.has(b"StructParents")||d.has(b"B"){return Err(unsupported())}
    Ok(d)
}
fn annotation_refs(doc:&Document,page:ObjectId)->EditResult<Vec<Object>>{
    let d=doc.get_dictionary(page)?;let Ok(v)=d.get(b"Annots")else{return Ok(Vec::new())};
    let v=resolve(doc,v).ok_or_else(unsupported)?;
    if matches!(v,Object::Null){return Ok(Vec::new())}Ok(v.as_array()?.clone())
}
fn object_type(doc:&Document,id:ObjectId,k:&[u8])->bool{
    doc.get_dictionary(id).ok().and_then(|d|d.get(b"Type").ok()).and_then(|v|resolve(doc,v)).and_then(|v|v.as_name().ok())==Some(k)
}
fn map_refs(object:&mut Object,map:&HashMap<ObjectId,ObjectId>){
    match object{
        Object::Reference(id)=>if let Some(new)=map.get(id){*id=*new},
        Object::Array(v)=>for o in v{map_refs(o,map)},
        Object::Dictionary(d)=>for (_,o) in d.iter_mut(){map_refs(o,map)},
        Object::Stream(s)=>for (_,o) in s.dict.iter_mut(){map_refs(o,map)},
        _=>{}
    }
}
fn rename_owned(object:&mut Object,id:ObjectId){
    if let Ok(d)=object.as_dict_mut(){
        if d.get(b"NM").ok().and_then(|nm|decode_text_string(nm).ok()).is_some_and(|nm|nm.starts_with("ScoreDraw-mark-")){
            d.set("NM",text_string(&format!("ScoreDraw-mark-{}",id.0)));
        }
    }
}
fn duplicate(doc:&mut Document,original:ObjectId,root:ObjectId)->EditResult<ObjectId>{
    let mut d=page_dict(doc,original)?;let id=doc.new_object_id();let mut annots=annotation_refs(doc,original)?;
    let mut map=HashMap::from([(original,id)]);
    for o in &annots{if let Ok(old)=o.as_reference(){if map.contains_key(&old){return Err(unsupported())}map.insert(old,doc.new_object_id());}else if o.as_dict().is_err(){return Err(unsupported())}}
    let originals:Vec<_>=map.iter().filter(|(old,_)|**old!=original).map(|(old,new)|(*old,*new)).collect();
    for (old,new) in originals{
        let mut o=doc.get_object(old)?.clone();let a=o.as_dict()?;
        for key in [b"Popup".as_slice(),b"IRT",b"Parent"]{if let Ok(r)=a.get(key).and_then(Object::as_reference)&&!map.contains_key(&r){return Err(unsupported())}}
        if a.get(b"Subtype").and_then(Object::as_name).is_ok_and(|s|s==b"Widget"){return Err(unsupported())}
        map_refs(&mut o,&map);o.as_dict_mut()?.set("P",Object::Reference(id));rename_owned(&mut o,new);doc.set_object(new,o);
    }
    for o in &mut annots{
        map_refs(o,&map);
        if let Object::Dictionary(a)=o{
            if [b"Popup".as_slice(),b"IRT",b"Parent"].iter().any(|k|a.has(k)){return Err(unsupported())}
            a.set("P",Object::Reference(id));let new=doc.new_object_id();rename_owned(o,new);doc.set_object(new,o.clone());*o=Object::Reference(new);
        }
    }
    if !annots.is_empty(){d.set("Annots",annots)}else{d.remove(b"Annots");}
    d.set("Parent",Object::Reference(root));doc.set_object(id,d);Ok(id)
}
struct Importer<'a>{source:&'a Document,dest:&'a mut Document,map:HashMap<ObjectId,ObjectId>,pages:HashSet<ObjectId>}
impl Importer<'_>{
    fn copy(&mut self,o:Object,depth:usize)->EditResult<Object>{
        if depth>128{return Err(unsupported())}
        Ok(match o{
            Object::Reference(old)=>{
                if let Some(id)=self.map.get(&old){Object::Reference(*id)}
                else{
                    if self.pages.contains(&old)||object_type(self.source,old,b"Pages")||object_type(self.source,old,b"Catalog"){return Err(unsupported())}
                    let id=self.dest.new_object_id();self.map.insert(old,id);
                    let mut o=self.copy(self.source.get_object(old)?.clone(),depth+1)?;rename_owned(&mut o,id);
                    self.dest.set_object(id,o);Object::Reference(id)
                }
            },
            Object::Array(v)=>Object::Array(v.into_iter().map(|o|self.copy(o,depth+1)).collect::<EditResult<_>>()?),
            Object::Dictionary(d)=>Object::Dictionary(self.copy_dict(d,depth+1)?),
            Object::Stream(mut s)=>{s.dict=self.copy_dict(s.dict,depth+1)?;Object::Stream(s)},
            other=>other
        })
    }
    fn copy_dict(&mut self,d:Dictionary,depth:usize)->EditResult<Dictionary>{
        let mut result=Dictionary::new();for(k,v)in d.iter(){result.set(k.clone(),self.copy(v.clone(),depth+1)?);}Ok(result)
    }
}
fn import_pages(doc:&mut Document,source:&ScoreFile,indices:&[u32],root:ObjectId)->EditResult<HashMap<u32,ObjectId>>{
    let foreign=Document::load_from(source.open_checked()?)?;guard(&foreign,true)?;
    let header=foreign.version.parse::<f32>().map_err(|_|unsupported())?;
    let declared=foreign.catalog()?.get(b"Version").ok().and_then(|v|resolve(&foreign,v)).and_then(|v|v.as_name().ok())
        .and_then(|v|std::str::from_utf8(v).ok()).and_then(|v|v.parse::<f32>().ok()).unwrap_or(header);
    let version=header.max(declared);if !(1.0..=2.0).contains(&version){return Err(unsupported())}
    if version>doc.version.parse::<f32>().unwrap_or(0.0){doc.version=format!("{version:.1}");}
    let all=foreign.get_pages();
    let mut map=HashMap::new();let mut result=HashMap::new();
    for &page in indices{let old=*all.get(&(page+1)).ok_or_else(unsupported)?;let new=doc.new_object_id();map.insert(old,new);result.insert(page,new);}
    let mut copier=Importer{source:&foreign,dest:doc,map,pages:all.values().copied().collect()};
    for (&page,&id) in &result{let d=page_dict(&foreign,all[&(page+1)])?;let mut d=copier.copy_dict(d,0)?;d.set("Parent",Object::Reference(root));copier.dest.set_object(id,d);}
    source.open_checked()?;Ok(result)
}
fn rotate_json(mark:&mut serde_json::Value,turn:i64)->EditResult<()>{
    let rotate=|x:f64,y:f64|match turn{90=>(1.0-y,x),180=>(1.0-x,1.0-y),270=>(y,1.0-x),_=>(x,y)};
    let num=|v:&serde_json::Value,k:&str|v.get(k).and_then(serde_json::Value::as_f64).ok_or_else(unsupported);
    match mark.get("kind").and_then(serde_json::Value::as_str){
        Some("stroke")=>for p in mark.get_mut("points").and_then(serde_json::Value::as_array_mut).ok_or_else(unsupported)?{
            let(x,y)=rotate(num(p,"x")?,num(p,"y")?);p["x"]=x.into();p["y"]=y.into();
        },
        Some("shape")=>{
            if mark.get("staff").and_then(serde_json::Value::as_bool)==Some(true)&&turn%180!=0{return Err(unsupported())}
            let b=mark.get_mut("bounds").ok_or_else(unsupported)?;let(x,y,w,h)=(num(b,"x")?,num(b,"y")?,num(b,"w")?,num(b,"h")?);
            let(a,z)=(rotate(x,y),rotate(x+w,y+h));b["x"]=a.0.min(z.0).into();b["y"]=a.1.min(z.1).into();
            b["w"]=(a.0-z.0).abs().into();b["h"]=(a.1-z.1).abs().into();
        },
        _=>return Err(unsupported())
    }Ok(())
}
fn rotate_page(doc:&mut Document,id:ObjectId,turn:i64)->EditResult<()>{
    if turn==0{return Ok(())}let current=inherited(doc,id,b"Rotate").and_then(|v|v.as_i64().ok()).unwrap_or(0);
    if current%90!=0{return Err(unsupported())}
    let mut annots=annotation_refs(doc,id)?;
    for item in &mut annots{
        let o=if let Ok(old)=item.as_reference(){doc.get_object_mut(old)?}else{item};
        let d=o.as_dict_mut()?;
        if let Ok(payload)=d.get(b"SDMark"){
            let payload=decode_text_string(payload)?;let mut value:serde_json::Value=serde_json::from_str(&payload)?;
            rotate_json(&mut value,turn)?;d.set("SDMark",text_string(&serde_json::to_string(&value)?));
        }
    }
    let page=doc.get_dictionary_mut(id)?;if !annots.is_empty(){page.set("Annots",annots)}
    page.set("Rotate",(current+turn).rem_euclid(360));Ok(())
}
fn restructure(doc:&mut Document,plan:&Plan)->EditResult<()>{
    guard(doc,false)?;let pages=doc.get_pages();if pages.len()!=plan.initial.len()||plan.pages.is_empty(){return Err(unsupported())}
    let root=doc.catalog()?.get(b"Pages")?.as_reference()?;let old_ids:Vec<_>=pages.values().copied().collect();
    let mut imported:Vec<(ScoreFile,Vec<u32>)>=Vec::new();
    for p in &plan.pages{if let Origin::Imported(s,n)=&p.origin{
        if let Some((_,ns))=imported.iter_mut().find(|(source,_)|source==s){if !ns.contains(n){ns.push(*n);}}
        else{imported.push((s.clone(),vec![*n]));}
    }}
    let mut foreign=Vec::new();for(s,ns)in imported{foreign.push((s.clone(),import_pages(doc,&s,&ns,root)?));}
    // Flatten the page tree only after materializing inherited attributes; retain original leaf IDs.
    let inherited_pages:Vec<_>=old_ids.iter().map(|id|page_dict(doc,*id)).collect::<EditResult<_>>()?;
    for (old,mut d) in old_ids.iter().copied().zip(inherited_pages){d.set("Parent",Object::Reference(root));doc.set_object(old,d);}
    let mut used=HashSet::new();let mut ordered=Vec::new();
    // Reserve an original leaf identity for its original Plan row, regardless
    // of whether a duplicate was moved earlier. Bookmarks and page links must
    // not silently start targeting the duplicate when the original survives.
    let originals:HashSet<_>=plan.pages.iter().filter_map(|p|match p.origin{
        Origin::Original(n) if p.id==u64::from(n)=>Some(n),_=>None
    }).collect();
    for p in &plan.pages{
        let base=match &p.origin{
            Origin::Original(n)=>*old_ids.get(*n as usize).ok_or_else(unsupported)?,
            Origin::Imported(s,n)=>*foreign.iter().find(|(source,_)|source==s).and_then(|(_,pages)|pages.get(n)).ok_or_else(unsupported)?,
            Origin::Blank=>doc.add_object(dictionary!{"Type"=>"Page","Parent"=>Object::Reference(root),"MediaBox"=>vec![0.into(),0.into(),595.into(),842.into()],"Resources"=>Dictionary::new(),"Rotate"=>0})
        };
        let reserved=matches!(p.origin,Origin::Original(n) if originals.contains(&n)&&p.id!=u64::from(n));
        let id=if !reserved&&used.insert(base){base}else{duplicate(doc,base,root)?};ordered.push(id);
    }
    // Rotate only after cloning, so each duplicate has independent normalized annotation geometry.
    for(p,id)in plan.pages.iter().zip(ordered.iter().copied()){rotate_page(doc,id,p.turn)?;}
    let d=doc.get_dictionary_mut(root)?;d.set("Kids",ordered.iter().copied().map(Object::Reference).collect::<Vec<_>>());d.set("Count",ordered.len()as i64);
    // A surviving bookmark/link may not reference a removed physical page.
    let removed:HashSet<_>=old_ids.iter().copied().filter(|id|!used.contains(id)).collect();
    let removed_annotations:HashSet<_>=removed.iter().map(|id|annotation_refs(doc,*id)).collect::<EditResult<Vec<_>>>()?
        .into_iter().flatten().filter_map(|obj|obj.as_reference().ok()).collect();
    let live:HashSet<_>=doc.traverse_objects(|_|{}).into_iter().collect();
    if live.iter().any(|id|removed.contains(id)||removed_annotations.contains(id)){return Err(unsupported())}
    doc.objects.retain(|id,_|live.contains(id));
    if doc.get_pages().values().copied().collect::<Vec<_>>()!=ordered{return Err(unsupported())}Ok(())
}
pub(crate) fn save_structure(source:&ScoreFile,store:&Store,plan:&Plan,snapshots:&Snapshots)->EditResult<bool>{
    if !plan.changed(){return Ok(false)}let(_,mut doc)=load_writable(source)?;
    guard(&doc,false)?;
    let bookmarks=Bookmarks::draft(source,store)?;
    editable::write_pages(&mut doc,source,store,snapshots,false)?;
    if let Some(b)=&bookmarks{b.write_pdf(&mut doc)?;}
    restructure(&mut doc,plan)?;ensure_transparency(&mut doc);
    store.publish_pdf(source,|file|save(&mut doc,file))?;
    if bookmarks.is_some(){let _=std::fs::remove_file(store.bookmarks_path(source));}Ok(true)
}

#[cfg(test)]
mod tests{
    use super::*;
    fn fixture(path:&Path,count:u32,bookmarks:bool){
        let mut doc=Document::with_version("1.4");let root=doc.new_object_id();let mut pages=Vec::new();
        for n in 0..count{
            let page=doc.add_object(dictionary!{"Type"=>"Page","Parent"=>Object::Reference(root),"MediaBox"=>vec![0.into(),0.into(),300.into(),600.into()],"Resources"=>Dictionary::new(),"TestPage"=>n as i64});
            let a=doc.add_object(dictionary!{"Type"=>"Annot","Subtype"=>"Text","Rect"=>vec![1.into(),2.into(),3.into(),4.into()],"P"=>Object::Reference(page),"Contents"=>text_string("native annotation")});
            doc.get_dictionary_mut(page).unwrap().set("Annots",vec![Object::Reference(a)]);pages.push(page);
        }
        doc.set_object(root,dictionary!{"Type"=>"Pages","Kids"=>pages.iter().copied().map(Object::Reference).collect::<Vec<_>>(),"Count"=>count as i64});
        let catalog=doc.add_object(dictionary!{"Type"=>"Catalog","Pages"=>Object::Reference(root)});doc.trailer.set("Root",Object::Reference(catalog));
        if bookmarks{let mut b=Bookmarks::default();b.insert(BookmarkPosition::Last,"test".into(),2);b.write_pdf(&mut doc).unwrap();}doc.save(path).unwrap();
    }
    #[test]fn structure_plan_moves_selects_duplicates_undo_and_redo(){
        let mut p=Plan::new(4);p.select(1,false,false);p.select(2,true,false);p.move_selected(4);
        assert_eq!(p.pages.iter().map(|p|p.id).collect::<Vec<_>>(),[0,3,1,2]);p.duplicate();assert_eq!(p.pages.len(),6);
        p.rotate(90);assert!(p.pages[4..].iter().all(|p|p.turn==90));p.undo();assert!(p.pages.iter().all(|p|p.turn==0));p.redo();assert!(p.delete());assert_eq!(p.pages.len(),4);p.select_all();assert!(!p.delete());
    }
    #[test]fn structure_pdf_preserves_bookmark_native_annotations_and_imports(){
        let scratch=data::Scratch::new();let path=scratch.0.join("original.pdf");let import=scratch.0.join("insert.pdf");fixture(&path,3,true);fixture(&import,1,false);
        let store=Store::at(scratch.0.join("state"));let(source,_)=ScoreFile::open(&path).unwrap();let before=std::fs::read(&path).unwrap();
        let old_ids=Document::load(&path).unwrap().get_pages();let(import,n)=import_source(&import).unwrap();assert_eq!(n,1);
        let mut plan=Plan::new(3);plan.select(1,false,false);plan.move_selected(0);plan.duplicate();plan.rotate(90);
        plan.select(3,false,false);assert!(plan.delete());plan.insert([Origin::Blank,Origin::Imported(import,0)]);
        assert_eq!(std::fs::read(&path).unwrap(),before);assert!(save_structure(&source,&store,&plan,&Snapshots::new()).unwrap());
        let doc=Document::load(&path).unwrap();let ordered=doc.get_pages();assert_eq!(ordered.len(),5);
        assert_eq!(ordered[&1],old_ids[&2]);let b=Bookmarks::from_pdf(&doc).unwrap();assert_eq!(b.entries[0].page,Some(1));
        assert_eq!(doc.get_dictionary(ordered[&2]).unwrap().get(b"Rotate").unwrap().as_i64().unwrap(),90);
        let a=annotation_refs(&doc,ordered[&1]).unwrap()[0].as_reference().unwrap();let c=annotation_refs(&doc,ordered[&2]).unwrap()[0].as_reference().unwrap();
        assert_ne!(a,c);assert_eq!(doc.get_dictionary(c).unwrap().get(b"P").unwrap().as_reference().unwrap(),ordered[&2]);assert!(source.open_checked().is_err());
    }
    #[test]fn structure_fails_closed_for_unreadable_bookmark_draft(){
        let scratch=data::Scratch::new();let path=scratch.0.join("score.pdf");fixture(&path,3,true);
        let before=std::fs::read(&path).unwrap();let(source,_)=ScoreFile::open(&path).unwrap();
        let store=Store::at(scratch.0.join("state"));let draft=store.bookmarks_path(&source);
        // A non-file at the draft location must not be interpreted as no draft.
        std::fs::create_dir_all(&draft).unwrap();
        assert!(Bookmarks::draft(&source,&store).is_err());
        let mut plan=Plan::new(3);plan.select(1,false,false);plan.rotate(90);
        assert!(save_structure(&source,&store,&plan,&Snapshots::new()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(),before);
        assert!(draft.is_dir());assert!(source.open_checked().is_ok());
    }
    #[test]fn structure_rejects_deleting_bookmarked_page_and_keeps_bytes(){
        let scratch=data::Scratch::new();let path=scratch.0.join("score.pdf");fixture(&path,3,true);let bytes=std::fs::read(&path).unwrap();
        let(source,_)=ScoreFile::open(&path).unwrap();let store=Store::at(scratch.0.join("state"));let mut p=Plan::new(3);
        p.select(1,false,false);assert!(p.delete());assert!(save_structure(&source,&store,&p,&Snapshots::new()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(),bytes);assert!(source.open_checked().is_ok());
    }
    #[test]fn structure_owned_mark_reopens_after_rotation_and_duplication(){
        let scratch=data::Scratch::new();let path=scratch.0.join("score.pdf");fixture(&path,2,false);
        let(source,_)=ScoreFile::open(&path).unwrap();let store=Store::at(scratch.0.join("state"));
        let marks:Vec<Mark>=serde_json::from_value(serde_json::json!([{"kind":"stroke","variable":false,"style":{"color":255,"opacity":255,"width":0.01},"points":[{"x":0.2,"y":0.3,"pressure":1.0},{"x":0.4,"y":0.6,"pressure":1.0}]}])).unwrap();
        let snapshots=HashMap::from([(store.page_path(&source,0),Arc::new(PageMarks::original(marks)))]);
        let mut p=Plan::new(2);p.select(0,false,false);p.rotate(90);p.duplicate();
        assert!(save_structure(&source,&store,&p,&snapshots).unwrap());
        let reopened=editable::read_owned_from(std::fs::File::open(&path).unwrap()).unwrap();
        let a=&reopened[&0][0];let b=&reopened[&1][0];assert_ne!(a.0,b.0);
        for (_,mark)in[a,b]{let geometry=serde_json::to_value(mark).unwrap();let point=&geometry["points"][0];
            assert!((point["x"].as_f64().unwrap()-0.7).abs()<0.0001);assert!((point["y"].as_f64().unwrap()-0.2).abs()<0.0001);
        }
        let doc=Document::load(&path).unwrap();let pages=doc.get_pages();
        assert_eq!(doc.get_dictionary(pages[&1]).unwrap().get(b"Rotate").unwrap().as_i64().unwrap(),90);
        assert_eq!(doc.get_dictionary(pages[&2]).unwrap().get(b"Rotate").unwrap().as_i64().unwrap(),90);
    }
    #[test]fn structure_duplicate_before_original_preserves_bookmark_target(){
        let scratch=data::Scratch::new();let path=scratch.0.join("score.pdf");fixture(&path,3,true);
        let source_doc=Document::load(&path).unwrap();let original=source_doc.get_pages()[&2];
        let(source,_)=ScoreFile::open(&path).unwrap();let store=Store::at(scratch.0.join("state"));
        let mut p=Plan::new(3);p.select(1,false,false);p.duplicate();p.rotate(90);p.move_selected(0);
        assert_eq!(p.pages.iter().map(|p|p.id).collect::<Vec<_>>(),[3,0,1,2]);
        assert_eq!(p.position(1),2);
        assert!(save_structure(&source,&store,&p,&Snapshots::new()).unwrap());
        let doc=Document::load(&path).unwrap();let pages=doc.get_pages();
        assert_eq!(pages[&3],original);assert_ne!(pages[&1],original);
        assert_eq!(doc.get_dictionary(pages[&1]).unwrap().get(b"Rotate").unwrap().as_i64().unwrap(),90);
        assert_ne!(doc.get_dictionary(original).unwrap().get(b"Rotate").and_then(Object::as_i64).ok(),Some(90));
        assert_eq!(Bookmarks::from_pdf(&doc).unwrap().entries[0].page,Some(3));
    }
    #[test]fn structure_private_mark_rotation(){
        let mut mark=serde_json::json!({"kind":"stroke","points":[{"x":0.2,"y":0.3,"pressure":1.0}]});
        rotate_json(&mut mark,90).unwrap();assert!((mark["points"][0]["x"].as_f64().unwrap()-0.7).abs()<0.0001);
        assert!((mark["points"][0]["y"].as_f64().unwrap()-0.2).abs()<0.0001);
    }
}
