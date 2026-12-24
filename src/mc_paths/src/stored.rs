//! Оборотна текстова форма шляху для збереження (DR-421, SPEC path-forms
//! PF-1.1). Складає її `mc_vfs::VfsPath::stored` (і `DocPlace`, `Tilde`), а
//! приймають записувачі валізи й стану: точка повернення, історія каталогів,
//! список сесії, ключ позицій. Форма для показу — `String`, і туди вона не
//! лізе (DR-506). Тип — тут, а не в `mc_vfs`: формат валізи (`mc_valise`)
//! шляхів VFS не знає.

/// Текст шляху, який читається назад тим самим шляхом.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Stored(String);

impl Stored {
    /// Лише для того, хто кодує шлях (`mc_vfs`): текст, уже складений
    /// оборотно.
    #[doc(hidden)]
    pub fn encoded(text: String) -> Self {
        Stored(text)
    }

    /// Текст, прочитаний з файла, куди його записали цією формою.
    pub fn read(text: impl Into<String>) -> Self {
        Stored(text.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
