//! Сокет екземпляра процесу (archReview261122 П5, `Instance`): один Opsbox на
//! обліковий запис слухає свій сокет, і прибрати файл
//! сокета може лише той, хто його створив, — за пристроєм і inode, а не
//! за шляхом. Наступник, що зайняв місце, свого сокета від попередника не
//! втрачає (codeReview261009 #43).

use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

/// Сокет, який слухає цей процес.
pub struct OwnedSocket {
    path: PathBuf,
    /// Пристрій і inode файла, який створив цей процес; `None` — файл
    /// прибрано.
    id: Option<(u64, u64)>,
}

fn file_id(path: &Path) -> Option<(u64, u64)> {
    std::fs::symlink_metadata(path).ok().map(|meta| (meta.dev(), meta.ino()))
}

impl OwnedSocket {
    /// Зайняти місце `path`: файл, що лишився від попередника, геть. Кликати,
    /// лише коли місце вже наше (замок, зупинений попередник, P-4.6).
    pub fn bind(path: &Path) -> std::io::Result<(Self, UnixListener)> {
        // Попередник уже не живе (так каже викликач), а його файл — не наш.
        // Тут, і лише тут, прибирається файл, створений не нами.
        let _ = std::fs::remove_file(path);
        let mut socket = Self { path: path.to_path_buf(), id: None };
        let listener = socket.listen()?;
        Ok((socket, listener))
    }

    fn listen(&mut self) -> std::io::Result<UnixListener> {
        use std::os::unix::fs::PermissionsExt as _;
        let listener = UnixListener::bind(&self.path)?;
        std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600))?;
        self.id = file_id(&self.path);
        Ok(listener)
    }

    /// Нових з'єднань не приймати: файл сокета геть, якщо за шляхом досі наш.
    pub fn withdraw(&mut self) {
        if let Some(id) = self.id.take()
            && file_id(&self.path) == Some(id)
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// Сокет знову на місце (з'єднання стали в чергу, поки його не було). За
    /// шляхом уже чужий — місця нема, і це помилка.
    pub fn rebind(&mut self) -> std::io::Result<UnixListener> {
        self.withdraw();
        self.listen()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        self.withdraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn чужого_сокета_не_прибирає() {
        let dir = std::env::temp_dir().join(format!("zmc-instance-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.sock");
        let (mut ours, listener) = OwnedSocket::bind(&path).unwrap();
        drop(listener);
        // Наступник зайняв місце.
        let (theirs, _listener) = OwnedSocket::bind(&path).unwrap();
        ours.withdraw();
        assert!(path.exists(), "сокет наступника лишився");
        drop(theirs);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
