//! Claude Code на хості табору (doc/SPEC-zmc.md §31):
//! проєкти й chats Claude Code (`claude`) і транскрипт chat як байти
//! (`transcript`). Агент — термінальний `claude`; ZMC не ACP-клієнт
//! (DR-143). Без GPUI: це викликає Opsbox.

pub mod claude;
pub mod transcript;
