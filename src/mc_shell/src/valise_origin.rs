//! Оригінал валізи за поінтером (P-12.1, SPEC §38 SC-2.4): Pult лише вигрібає
//! його в кеш і зберігає з кешу командою (doc/SPEC-zmc.md §30.17 розділ 6) —
//! системним `ssh` до машини валізи. Розкладку файлів на диску — і кеш
//! поінтера, і його заміну — знає `mc_valise::store` (PS-6.1,
//! codeReview261011 R-19).

use std::cell::RefCell;
use std::rc::Rc;

use mc_vfs::ssh::{Questions, Ran, Ssh};

/// Оригінал валізи за поінтером: каталог валізи на машині валізи.
#[derive(Clone)]
pub struct Origin {
    machine: Ssh,
    /// Каталог валізи виразом shell на тій машині.
    dir: String,
    /// Відбиток оригіналу, з якого вигребено кеш чи в який його записано
    /// востаннє (valise-file VF-2.1, R-16): збереження звіряє з ним, чи
    /// оригінал не змінився відтоді в іншому місці.
    stamp: Rc<RefCell<Option<String>>>,
}

/// Одинарні лапки shell.
fn quote(text: &str) -> String {
    mc_paths::shell::quote(text)
}

impl Origin {
    /// Валіза `name` на машині `machine`: поінтер на поінтер і відсутня
    /// валіза — помилки для людини (P-10.5). `create` — відсутню створити з
    /// порожнім default camp (`ptr->host:valise`, P-13.2).
    pub async fn open(machine: &str, name: &str, create: bool, questions: &Questions) -> Result<Self, String> {
        let server = mc_vfs::Server::parse(machine).ok_or_else(|| format!("Cannot use the machine address \"{machine}\""))?;
        let machine = Ssh::to(&server);
        machine.open(questions).await.map_err(|err| err.to_string())?;
        let dir = format!("\"{}\"/{}", mc_valise::REMOTE_VALISES_DIR, quote(name));
        let check = format!(
            "d={dir}; if [ -L \"$d\" ]; then echo pointer; elif [ -d \"$d\" ]; then echo valise; else echo none; fi"
        );
        let ran = run(&machine, &check, None).await?;
        match String::from_utf8_lossy(&ran.stdout).trim() {
            "valise" => Ok(Origin { machine, dir, stamp: Rc::default() }),
            "pointer" => Err("Valise pointer points to another pointer".into()),
            "none" if create => {
                let conf = mc_valise::ValiseConf::new("").map_err(|err| err.to_string())?;
                let command = format!(
                    "d={dir}; mkdir -p \"$d\" && cat > \"$d/{}\"",
                    mc_valise::files::VALISE_CONF
                );
                ok(run(&machine, &command, Some(conf.render().into_bytes())).await?)?;
                Ok(Origin { machine, dir, stamp: Rc::default() })
            }
            "none" => Err(format!("There is no valise \"{name}\" there")),
            // Відповіді нема: причина — словами машини чи кінцем команди
            // (обрив — «the connection was lost», PT-7.10).
            _ => Err(ran.output().err().map_or_else(|| "The machine gave no answer".to_string(), |failure| failure.to_string())),
        }
    }

    /// Вигребти оригінал у кеш `cache` замість того, що там було (VL-6.1):
    /// архівом `tar`, без `chats/` (DR-148).
    pub async fn fetch(&self, cache: &mc_valise::store::Store) -> Result<(), String> {
        let command = format!("cd {} && tar -cf - --exclude=./chats .", self.dir);
        let archive = run(&self.machine, &command, None).await?.output().map_err(|failure| failure.to_string())?;
        let cache = cache.clone();
        smol::unblock(move || cache.replace_with(archive)).await?;
        *self.stamp.borrow_mut() = self.current_stamp().await;
        Ok(())
    }

    /// Відбиток оригіналу зараз: контрольна сума того самого архіву, що
    /// вигрібається, — імена, розміри, час зміни й уміст файлів без `chats/`.
    /// `None` — машина його не дала: звірки тоді нема.
    async fn current_stamp(&self) -> Option<String> {
        let command = format!("cd {} && tar -cf - --exclude=./chats . | cksum", self.dir);
        match run(&self.machine, &command, None).await {
            Ok(ran) => ran.output().ok().map(|out| String::from_utf8_lossy(&out).trim().to_string()),
            Err(_) => None,
        }
    }

    /// Чи змінився оригінал після вигрібання чи останнього збереження
    /// (VF-2.1): тоді збереження затерло б чуже.
    pub async fn changed_elsewhere(&self) -> bool {
        let known = self.stamp.borrow().clone();
        match (known, self.current_stamp().await) {
            (Some(known), Some(now)) => known != now,
            _ => false,
        }
    }

    /// З'єднання з машиною валізи перед збереженням: спільне могло закритися
    /// без роботи, і тоді `ssh` спитає людину знову.
    pub async fn reach(&self, questions: &mc_vfs::ssh::Questions) -> mc_vfs::VfsResult<()> {
        self.machine.open(questions).await
    }

    /// Кеш `cache` — в оригінал, поверх того, що там є (VL-6.3, DR-148).
    pub async fn save(&self, cache: &mc_valise::store::Store) -> Result<(), String> {
        let cache = cache.clone();
        let archive = smol::unblock(move || cache.pack()).await?;
        let command = format!("cd {} && tar -xf -", self.dir);
        ok(run(&self.machine, &command, Some(archive)).await?)?;
        *self.stamp.borrow_mut() = self.current_stamp().await;
        Ok(())
    }
}

async fn run(machine: &Ssh, command: &str, input: Option<Vec<u8>>) -> Result<Ran, String> {
    machine.run(command, input, |_| {}).await.map_err(|err| err.to_string())
}

fn ok(ran: Ran) -> Result<(), String> {
    ran.output().map(drop).map_err(|failure| failure.to_string())
}

