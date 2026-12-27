//! Single-session, user-initiated bridge. Never run the editor elevated. The
//! elevated client can only *send* bounded JSON; ordinary Rust code writes it.
use std::{ffi::OsStr, fs, io::{self, Write}, mem::size_of, os::windows::{ffi::OsStrExt, io::{AsRawHandle,FromRawHandle,OwnedHandle},process::ExitStatusExt},path::{Path,PathBuf},process::ExitStatus,ptr::{null,null_mut},sync::{Arc,atomic::{AtomicBool,Ordering}},thread,time::{Duration,Instant,SystemTime,UNIX_EPOCH}};
use windows_sys::Win32::{Foundation::{ERROR_BROKEN_PIPE,ERROR_NO_DATA,ERROR_PIPE_CONNECTED,ERROR_PIPE_LISTENING,INVALID_HANDLE_VALUE,WAIT_OBJECT_0},Storage::FileSystem::{ReadFile,PIPE_ACCESS_INBOUND,FILE_FLAG_FIRST_PIPE_INSTANCE},System::{Pipes::{ConnectNamedPipe,CreateNamedPipeW,GetNamedPipeClientProcessId,PIPE_NOWAIT,PIPE_REJECT_REMOTE_CLIENTS},Threading::{GetExitCodeProcess,GetProcessId,WaitForSingleObject}},UI::Shell::{ShellExecuteExW,SHELLEXECUTEINFOW,SEE_MASK_NOCLOSEPROCESS,SEE_MASK_NOASYNC}};
fn hex(bytes:&[u8])->String { bytes.iter().map(|b|format!("{b:02x}")).collect() }
fn wide(s:&OsStr)->Vec<u16>{s.encode_wide().chain(Some(0)).collect()}
// Keep the exact reviewed helper and dependencies open without write/delete sharing
// through the child's entire session. Hashes come from the reproducible bridge build,
// never from a mutable manifest next to the executable.
#[cfg(windows)]
fn pin_files(root:&Path, manifest:&str)->io::Result<Vec<fs::File>> {
    use std::{collections::BTreeSet, io::Read, os::windows::fs::{MetadataExt,OpenOptionsExt}};
    use sha2::{Digest,Sha256};
    let bad=||io::Error::other("采样桥完整性检查失败；只允许本次构建的可信完整便携包");
    if root.ancestors().filter(|p|!p.as_os_str().is_empty()).any(|p|fs::symlink_metadata(p).map_or(true,|m|m.file_attributes() & 0x400 != 0)){return Err(bad())}
    let mut held=Vec::new();let mut names=BTreeSet::new();
    for line in manifest.lines(){
        let (want,name)=line.split_once('\t').ok_or_else(bad)?;
        if name.is_empty()||name.contains(['/', '\\', ':'])|| !names.insert(name.to_ascii_lowercase()){return Err(bad())}
        let file=root.join(name);
        if fs::symlink_metadata(&file)?.file_attributes() & 0x400 != 0 {return Err(bad())}
        let mut f=fs::OpenOptions::new().read(true).share_mode(1).open(&file)?;
        let mut hash=Sha256::new();let mut buf=[0u8;16384];
        loop {let n=f.read(&mut buf)?;if n==0{break} hash.update(&buf[..n]);}
        if hex(&hash.finalize())!=want{return Err(bad())}
        held.push(f);
    }
    for item in fs::read_dir(root)? {
        let item=item?;let name=item.file_name().to_string_lossy().to_ascii_lowercase();
        if item.file_type()?.is_dir() && name!="notices" || [".dll",".exe",".config",".manifest",".local"].iter().any(|ext|name.ends_with(ext))&&!names.contains(&name) {return Err(bad())}
    }
    if held.is_empty(){return Err(bad())}
    Ok(held)
}
pub struct Pending { pipe:OwnedHandle, process:OwnedHandle, pid:u32, pins:Vec<fs::File> }
pub struct Elevated { _pins:Vec<fs::File>, process:OwnedHandle, stop:Arc<AtomicBool>, worker:Option<thread::JoinHandle<()>> }
impl Pending {
    pub fn request(helper:&Path)->io::Result<Self>{
        // Never use PATH, scripts, environment commands, or a user-selected executable.
        if !helper.is_absolute() || helper.file_name()!=Some(OsStr::new("valkyrie-sensor-bridge.exe")) || !helper.is_file(){
            return Err(io::Error::other("缺少便携包中的采样桥"));
        }
        let pins=pin_files(helper.parent().unwrap(),include_str!("../../sensor-bridge/elevation-allowlist.tsv"))?;
        let name=format!("v360-rc1-{}-{}",std::process::id(),SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos());
        let full=wide(OsStr::new(&format!(r"\\.\pipe\{name}")));
        let pipe=unsafe { CreateNamedPipeW(full.as_ptr(),PIPE_ACCESS_INBOUND|FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_NOWAIT|PIPE_REJECT_REMOTE_CLIENTS,1,0,65536,0,null()) };
        if pipe==INVALID_HANDLE_VALUE { return Err(io::Error::last_os_error()); }
        let pipe=unsafe { OwnedHandle::from_raw_handle(pipe) };
        let exe=wide(helper.as_os_str());let dir=wide(helper.parent().unwrap().as_os_str());
        let verb=wide(OsStr::new("runas"));let args=wide(OsStr::new(&format!("--sample-to-pipe {name}")));
        let mut info=SHELLEXECUTEINFOW::default();
        info.cbSize=size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask=SEE_MASK_NOCLOSEPROCESS|SEE_MASK_NOASYNC;
        info.lpVerb=verb.as_ptr();info.lpFile=exe.as_ptr();info.lpDirectory=dir.as_ptr();info.lpParameters=args.as_ptr();info.nShow=0;
        if unsafe {ShellExecuteExW(&mut info)}==0 {return Err(io::Error::last_os_error());}
        if info.hProcess.is_null(){return Err(io::Error::other("未获得采样桥进程句柄"));}
        let process=unsafe{OwnedHandle::from_raw_handle(info.hProcess)};
        let pid=unsafe{GetProcessId(process.as_raw_handle())};
        if pid==0 {return Err(io::Error::last_os_error());}
        // Keep the regular sampler alive until the expected elevated process has
        // actually connected. First-instance + local pipe + exact live PID.
        let deadline=Instant::now()+Duration::from_secs(6);
        loop {
            if unsafe{ConnectNamedPipe(pipe.as_raw_handle(),null_mut())}!=0 {break}
            let e=io::Error::last_os_error();
            match e.raw_os_error().map(|x|x as u32) {
                Some(ERROR_PIPE_CONNECTED)=>break,
                Some(ERROR_PIPE_LISTENING) if Instant::now()<deadline=>thread::sleep(Duration::from_millis(30)),
                _=>return Err(e),
            }
        }
        let mut peer=0;
        if unsafe{GetNamedPipeClientProcessId(pipe.as_raw_handle(),&mut peer)}==0 || peer!=pid {
            return Err(io::Error::other("采样桥与已授权进程不匹配"));
        }
        Ok(Self{pipe,process,pid,pins})
    }
    pub fn receive(self,path:PathBuf)->io::Result<Elevated>{
        let Self{pipe,process,pid,pins}=self;
        let stop=Arc::new(AtomicBool::new(false));let flag=stop.clone();
        let worker=thread::Builder::new().name(format!("sensor-read-{pid}")).spawn(move ||{
            let mut buffer=Vec::new();let mut chunk=[0u8;16384];let mut catalog:Option<Vec<u8>>=None;
            while !flag.load(Ordering::Acquire){
                let mut got=0;
                let ok=unsafe{ReadFile(pipe.as_raw_handle(),chunk.as_mut_ptr(),chunk.len() as u32,&mut got,null_mut())};
                if ok==0{
                    let e=io::Error::last_os_error().raw_os_error().map(|x|x as u32);
                    if e==Some(ERROR_NO_DATA){thread::sleep(Duration::from_millis(100));continue}
                    if e==Some(ERROR_BROKEN_PIPE){break} break;
                }
                if got==0 {thread::sleep(Duration::from_millis(100));continue}
                buffer.extend_from_slice(&chunk[..got as usize]);
                if buffer.len()>2*1024*1024 {break}
                while let Some(end)=buffer.iter().position(|x|*x==b'\n'){
                    let mut line:Vec<_>=buffer.drain(..=end).collect();line.pop();
                    if line.last()==Some(&b'\r'){line.pop();}
                    if let Some(cat)=catalog.take() {
                        if let Err(_error)=publish(&path,&cat,&line) {return}
                    }else{catalog=Some(line)}
                }
            }
        })?;
        Ok(Elevated{_pins:pins,process,stop,worker:Some(worker)})
    }
}
fn replace(path:&Path,bytes:&[u8])->io::Result<()>{
    // Unique per-editor session; only this one low-privilege worker owns these two targets.
    let tmp=path.with_extension("incoming");
    let mut f=fs::File::create(&tmp)?;f.write_all(bytes)?;drop(f);fs::rename(&tmp,path)
}
fn publish(path:&Path,cat:&[u8],compact:&[u8])->io::Result<()>{
    if compact.len()>65536{return Err(io::Error::other("快照过大"))}
    let s:serde_json::Value=serde_json::from_slice(compact)?;
    let stamp=s["timestamp_ms"].as_u64().ok_or_else(||io::Error::other("缺少采样时间"))?;
    if cat!=b"null"{
        let c:serde_json::Value=serde_json::from_slice(cat)?;
        if c["timestamp_ms"].as_u64()!=Some(stamp)||!c["sensors"].is_array(){return Err(io::Error::other("目录与快照不一致"))}
        replace(&crate::telemetry::catalog::path_for(path),cat)?;
    }
    replace(path,compact)
}
impl Elevated{
    pub fn try_wait(&mut self)->io::Result<Option<ExitStatus>>{
        if unsafe{WaitForSingleObject(self.process.as_raw_handle(),0)}!=WAIT_OBJECT_0{return Ok(None)}
        let mut code=0;
        if unsafe{GetExitCodeProcess(self.process.as_raw_handle(),&mut code)}==0{return Err(io::Error::last_os_error())}
        Ok(Some(ExitStatus::from_raw(code)))
    }
    pub fn stop(&mut self)->io::Result<()>{
        self.disconnect();
        if unsafe{WaitForSingleObject(self.process.as_raw_handle(),4500)}!=WAIT_OBJECT_0{return Err(io::Error::other("等待采样桥断开超时"))}
        Ok(())
    }
    fn disconnect(&mut self){
        self.stop.store(true,Ordering::Release);
        if let Some(h)=self.worker.take(){let _=h.join();}
    }
    #[cfg(test)] pub fn id(&self)->u32{unsafe{GetProcessId(self.process.as_raw_handle())}}
}
impl Drop for Elevated{fn drop(&mut self){self.disconnect()}}
#[cfg(test)]mod tests{
 use super::*;
 #[test]fn hashes_and_extra_runtime_files_fail_before_a_privilege_prompt(){
    use sha2::{Digest,Sha256};
    let dir=std::env::temp_dir().join(format!("v360-pin-{}-{}",std::process::id(),SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&dir).unwrap();fs::write(dir.join("one.dll"),b"legitimate").unwrap();
    let ok=format!("{}\tone.dll\n",hex(&Sha256::digest(b"legitimate")));
    let handles=pin_files(&dir,&ok).unwrap();assert!(fs::write(dir.join("one.dll"),b"x").is_err());drop(handles);
    fs::write(dir.join("other.dll"),b"extra").unwrap();assert!(pin_files(&dir,&ok).is_err());
    fs::remove_file(dir.join("other.dll")).unwrap();fs::write(dir.join("one.dll"),b"changed").unwrap();
    assert!(pin_files(&dir,&ok).is_err());fs::remove_file(dir.join("one.dll")).unwrap();fs::remove_dir(&dir).unwrap();
 }
 #[test]fn timestamp_mismatch_and_missing_data_do_not_create_a_snapshot(){
    let p=std::env::temp_dir().join("v360-rc1-no-output-dir").join("telemetry.json");
    assert!(publish(&p,br#"{"timestamp_ms":1,"sensors":[]}"#,br#"{"timestamp_ms":2}"#).is_err());
    assert!(publish(&p,b"null",b"{}").is_err()); assert!(publish(&p,b"null",&vec![0;65537]).is_err());
 }
}
