use crate::bits::{ Code, Fault, Result };
use std::ffi::OsString;
use std::fs::{ self, File, OpenOptions };
use std::io::{ BufWriter, Write };
use std::path::{ Path, PathBuf };
use std::sync::atomic::{ AtomicU64, Ordering };

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

struct Staged {
    path: PathBuf,
    committed: bool,
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create(path: &Path) -> Result<(Staged, File)> {
    let destination = path
        .file_name()
        .ok_or_else(|| { Fault::new(Code::Input, 0, "output path must name a file") })?;
    for _ in 0..64 {
        let nonce = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(".");
        name.push(destination);
        name.push(format!(".{}.{nonce}.part", std::process::id()));
        let candidate = path.with_file_name(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&candidate) {
            Ok(file) => {
                return Ok((Staged { path: candidate, committed: false }, file));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                continue;
            }
            Err(error) => {
                return Err(Fault::io(0, error));
            }
        }
    }
    Err(Fault::new(Code::Io, 0, "could not create a unique sibling staging file"))
}

pub fn atomic_output<T>(
    path: &Path,
    action: impl FnOnce(&mut BufWriter<File>) -> Result<T>
) -> Result<T> {
    let (mut staged, file) = create(path)?;
    let mut writer = BufWriter::new(file);
    let result = action(&mut writer)?;
    writer.flush().map_err(|error| Fault::io(0, error))?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|error| Fault::io(0, error))?;
    drop(writer);
    fs::rename(&staged.path, path).map_err(|error| Fault::io(0, error))?;
    staged.committed = true;
    Ok(result)
}
