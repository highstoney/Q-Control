//! Experimental external daemon bridge for exactly 1b1c:1b8b.
//! No USB writes, no ckb command pipe writes, no GPL code is linked/copied.
//! Reference: ckb-next public daemon manual (notify text interface).
use crate::{CONTROL_COUNT,DPI_CONTROL,SIDE_BUTTON_COUNT};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, ErrorKind};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const VID: &str = "1b1c";
const PID: &str = "1b8b";
const NOTIFY: &str = "notify9";

fn bounded_text(p:&Path) -> Option<String> {
    let m=fs::symlink_metadata(p).ok()?;
    if !m.is_file() || m.len()>4096 {return None}
    let mut f=OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK).open(p).ok()?;
    let mut b=Vec::new();f.by_ref().take(4097).read_to_end(&mut b).ok()?;
    if b.len()>4096 {return None}
    String::from_utf8(b).ok().map(|x|x.trim().to_owned())
}
fn physical_count(root:&Path)->usize {
    fs::read_dir(root.join("bus/usb/devices")).ok().into_iter().flatten().flatten()
        .filter(|e| bounded_text(&e.path().join("idVendor")).as_deref()==Some(VID)
            && bounded_text(&e.path().join("idProduct")).as_deref()==Some(PID)).count()
}
fn gui_running()->bool {
    std::fs::read_dir("/proc").ok().into_iter().flatten().flatten()
        .filter(|e|e.file_name().to_string_lossy().bytes().all(|c|c.is_ascii_digit()))
        .any(|e|bounded_text(&e.path().join("comm")).as_deref()==Some("ckb-next"))
}
#[derive(Clone,Debug)]
pub struct Status {pub physical:usize,pub daemon_nodes:usize,pub notify_ready:bool,pub rgb_reported:bool,pub dpi_reported:bool,pub reason:String, node:Option<PathBuf>}
fn status_at(sys:&Path,dev:&Path,owner:u32,gui:bool)->Status {
    let physical=physical_count(sys);
    let mut matches=Vec::new();
    if let Ok(entries)=fs::read_dir(dev) {
        for e in entries.flatten() {
            let name=e.file_name();let n=name.to_string_lossy();
            if !n.strip_prefix("ckb").is_some_and(|x|!x.is_empty()&&x!="0"&&x.bytes().all(|b|b.is_ascii_digit())){continue}
            let p=e.path();let Ok(m)=fs::symlink_metadata(&p) else{continue};
            if !m.is_dir()||m.uid()!=owner||m.mode()&0o002!=0 {continue}
            if bounded_text(&p.join("productid")).as_deref()==Some(PID) {
                let features=bounded_text(&p.join("features")).unwrap_or_default();
                if features.split_whitespace().next()==Some("corsair"){matches.push((p,features))}
            }
        }
    }
    let mut result=Status{physical,daemon_nodes:matches.len(),notify_ready:false,rgb_reported:false,dpi_reported:false,reason:String::new(),node:None};
    if physical!=1 {result.reason=format!("Expected exactly one physical 1b1c:1b8b; found {physical}");return result}
    if matches.len()!=1 {result.reason=format!("Expected one ckb-next exact productid 1b8b; found {}",matches.len());return result}
    let (p,features)=matches.pop().unwrap();
    let features:Vec<_>=features.split_whitespace().collect();
    result.rgb_reported=features.contains(&"rgb");
    result.dpi_reported=bounded_text(&p.join("dpi")).is_some();
    if !features.contains(&"notify")||!features.contains(&"bind"){result.reason="Daemon does not advertise notify + bind".into();return result}
    if gui {result.reason="Close ckb-next GUI before using its daemon adapter".into();return result}
    let path=p.join(NOTIFY);
    let good=fs::symlink_metadata(&path).ok().is_some_and(|m|m.file_type().is_fifo()&&m.uid()==owner);
    if !good {result.reason=format!("Dedicated notification FIFO missing: {} (see LEGACY-CKB.md)",path.display());return result}
    result.notify_ready=true;result.reason="Exact wired Scimitar and dedicated ckb notification FIFO found; hardware verification pending".into();result.node=Some(path);result
}
pub fn status()->Status {status_at(Path::new("/sys"),Path::new("/dev/input"),0,gui_running())}
/// Bounded parser for documented notifications. Never accepts ordinary keys,
/// arbitrary shell input, alternate devices or unknown controls.
#[derive(Default,Debug)]
pub struct VirtualMouse{mask:u16,connected:bool}
impl VirtualMouse {
    pub fn connect(&mut self,vid:u16,pid:u16)->bool {
        self.mask=0;self.connected=vid==0x1b1c&&pid==0x1b8b;self.connected
    }
    pub fn disconnect(&mut self)->u16 {self.connected=false;self.mask=0;0}
    pub fn notification(&mut self,line:&str)->Option<u16>{
        if !self.connected||line.len()>80{return None}
        let mut words=line.split_ascii_whitespace();
        if words.next()!=Some("key"){return None}
        let token=words.next()?;if words.next().is_some(){return None}
        let (pressed,name)=if let Some(n)=token.strip_prefix('+'){(true,n)}else if let Some(n)=token.strip_prefix('-'){(false,n)}else{return None};
        let index=if name=="dpiup"{DPI_CONTROL}else{
            let n=name.strip_prefix("thumb")?.parse::<usize>().ok()?;
            if !(1..=SIDE_BUTTON_COUNT).contains(&n)||name!=format!("thumb{n}"){return None}n-1
        };
        let old=self.mask;
        if pressed {self.mask|=1<<index}else{self.mask&=!(1<<index)}
        (old!=self.mask).then_some(self.mask)
    }
}
/// Synthetic report envelope solely for feeding Q-Control's existing debouncer.
/// This is NOT a raw legacy USB report and is never transmitted to hardware.
pub fn internal_report(mask:u16)->[u8;6] {
    let bitmask=mask&((1u16<<CONTROL_COUNT)-1);
    let w=crate::input::word_from_controls(bitmask).to_le_bytes();
    [0,2,w[0],w[1],w[2],w[3]]
}
pub struct Reader{file:File,path:PathBuf,identity:(u64,u64),mouse:VirtualMouse,buffer:Vec<u8>,checked:std::time::Instant}
impl Reader {
    pub fn open()->Result<Self,String>{
        let s=status();let path=s.node.ok_or(s.reason)?;
        let file=OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK|libc::O_NOFOLLOW|libc::O_CLOEXEC)
            .open(&path).map_err(|e|format!("Cannot open dedicated ckb notification FIFO: {e}"))?;
        let m=file.metadata().map_err(|e|e.to_string())?;
        if !m.file_type().is_fifo()||m.uid()!=0{return Err("Not a root-owned daemon FIFO".into())}
        let mut reader=Self{file,path,identity:(m.dev(),m.ino()),mouse:VirtualMouse::default(),buffer:Vec::new(),checked:std::time::Instant::now()};
        // Discard any queued notifications from before this explicit session.
        // FIFO must have a daemon writer; no arbitrary /dev node is opened.
        let mut buf=[0u8;512];for _ in 0..32 {match reader.file.read(&mut buf){
            Ok(0)=>return Err("Daemon notification writer not connected".into()),Ok(_)=>continue,
            Err(e) if e.kind()==ErrorKind::WouldBlock=>{reader.mouse.connect(0x1b1c,0x1b8b);return Ok(reader)},
            Err(e)=>return Err(e.to_string()),
        }}
        Err("Stale notification backlog; close other readers and re-arm daemon".into())
    }
    pub fn poll(&mut self)->Result<Vec<u16>,String>{
        if self.checked.elapsed()>=std::time::Duration::from_secs(1){let s=status();if !s.notify_ready||s.node.as_ref()!=Some(&self.path){return Err("Legacy device or daemon ownership changed; adapter stopped".into())}self.checked=std::time::Instant::now();}
        let m=fs::symlink_metadata(&self.path).map_err(|_|"Daemon notification disconnected")?;
        if !m.file_type().is_fifo()||(m.dev(),m.ino())!=self.identity||m.uid()!=0{return Err("Daemon FIFO changed; re-arm explicitly".into())}
        let mut masks=Vec::new();let mut b=[0u8;512];
        for _ in 0..16 {match self.file.read(&mut b){
            Ok(0)=>return Err("Daemon notification disconnected".into()),
            Ok(n)=>{self.buffer.extend_from_slice(&b[..n]);if self.buffer.len()>4096{return Err("Notification stream exceeded bounds".into())}
                while let Some(i)=self.buffer.iter().position(|b|*b==b'\n'){
                    let line=self.buffer.drain(..=i).collect::<Vec<_>>();
                    if let Ok(text)=std::str::from_utf8(&line){if let Some(m)=self.mouse.notification(text){masks.push(m)}}
                }},
            Err(e) if e.kind()==ErrorKind::WouldBlock=>return Ok(masks),
            Err(e)=>return Err(e.to_string()),
        }}
        Ok(masks)
    }
}
pub fn selftest()->Result<usize,String>{
    let mut m=VirtualMouse::default();let mut checks=0;
    for pid in [0x1bdb,0x1bdc,0x1be3]{if m.connect(0x1b1c,pid){return Err("Wrong PID accepted".into())}checks+=1}
    if !m.connect(0x1b1c,0x1b8b){return Err("Exact virtual device rejected".into())}checks+=1;
    for n in 1..=12{
        if m.notification(&format!("key +thumb{n}"))!=Some(1<<(n-1)){return Err("Press mismatch".into())}checks+=1;
        if m.notification(&format!("key +thumb{n}")).is_some(){return Err("Duplicate press".into())}checks+=1;
        if m.notification(&format!("key -thumb{n}"))!=Some(0){return Err("Release mismatch".into())}checks+=1;
    }
    if m.notification("key +dpiup")!=Some(1<<DPI_CONTROL){return Err("DPI press mismatch".into())}checks+=1;
    if m.notification("key -dpiup")!=Some(0){return Err("DPI release mismatch".into())}checks+=1;
    m.notification("key +thumb12");m.disconnect();if m.notification("key +thumb1").is_some(){return Err("Offline input accepted".into())}checks+=1;
    m.connect(0x1b1c,0x1b8b);if m.notification("key +thumb1")!=Some(1){return Err("Reconnect mismatch".into())}checks+=1;
    for line in ["key +a","key +thumb13","key +thumb01","key +thumb1 extra","key +dpidn","key +mouse1"]{if m.notification(line).is_some(){return Err("Foreign input accepted".into())}checks+=1;}
    Ok(checks)
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn exact_virtual_mouse(){assert!(selftest().unwrap()>=40);}
    #[test]fn fixture_exact_pid_and_fifo(){
        let d=tempfile::tempdir().unwrap();let sys=d.path().join("sys");let dev=d.path().join("input");
        let u=sys.join("bus/usb/devices/1-2");fs::create_dir_all(&u).unwrap();fs::write(u.join("idVendor"),VID).unwrap();fs::write(u.join("idProduct"),PID).unwrap();
        let c=dev.join("ckb1");fs::create_dir_all(&c).unwrap();fs::write(c.join("productid"),PID).unwrap();fs::write(c.join("features"),"corsair scimitar_elite rgb bind notify").unwrap();
        let owner=fs::metadata(&c).unwrap().uid();assert!(!status_at(&sys,&dev,owner,false).notify_ready);
        let path=std::ffi::CString::new(c.join(NOTIFY).as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe{libc::mkfifo(path.as_ptr(),0o600)},0);
        assert!(status_at(&sys,&dev,owner,false).notify_ready);assert!(!status_at(&sys,&dev,owner,true).notify_ready);
        fs::write(c.join("productid"),"1bdb").unwrap();assert!(!status_at(&sys,&dev,owner,false).notify_ready);
    }
}
