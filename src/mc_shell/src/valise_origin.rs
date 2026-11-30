//! Оригінал валізи за поінтером (P-12.1, SPEC §38 SC-2.4): Pult лише вигрібає
//! його в кеш і зберігає з кешу командою (doc/SPEC-zmc.md §30.17 розділ 6) —
//! через мультиплексор машини валізи. Розкладку файлів на диску — і кеш
//! поінтера, і його заміну — знає `mc_valise::store` (PS-6.1,
//! codeReview261011 R-19).

use std::rc::Rc;

use mc_session::remote::Machine;

/// Оригінал валізи за поінтером: каталог валізи на машині валізи.
#[derive(Clone)]
pub struct Origin {
    machine: Rc<Machine>,
    /// Каталог валізи виразом shell на тій машині.
    dir: String,
}

/// Одинарні лапки shell.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

impl Origin {
    /// Валіза `name` на машині `machine`: поінтер на поінтер і відсутня
    /// валіза — помилки для людини (P-10.5). `create` — відсутню створити з
    /// порожнім default camp (`ptr->host:valise`, P-13.2).
    pub async fn open(machine: &str, name: &str, create: bool, asker: std::rc::Rc<dyn mc_session::Asker>) -> Result<Self, String> {
        let machine = Machine::connect(machine, asker).await?;
        let dir = format!("\"{}\"/{}", mc_valise::REMOTE_VALISES_DIR, quote(name));
        let check = format!(
            "d={dir}; if [ -L \"$d\" ]; then echo pointer; elif [ -d \"$d\" ]; then echo valise; else echo none; fi"
        );
        let (out, err, _) = machine.run(&check, None).await?;
        match String::from_utf8_lossy(&out).trim() {
            "valise" => Ok(Origin { machine: Rc::new(machine), dir }),
            "pointer" => Err("Valise pointer points to another pointer".into()),
            "none" if create => {
                let conf = mc_valise::ValiseConf::new("").map_err(|err| err.to_string())?;
                let command = format!(
                    "d={dir}; mkdir -p \"$d\" && cat > \"$d/{}\"",
                    mc_valise::files::VALISE_CONF
                );
                ok(machine.run(&command, Some(conf.render().into_bytes())).await?)?;
                Ok(Origin { machine: Rc::new(machine), dir })
            }
            "none" => Err(format!("There is no valise \"{name}\" there")),
            _ => Err(String::from_utf8_lossy(&err).trim().to_string()),
        }
    }

    /// Вигребти оригінал у кеш `cache` замість того, що там було (VL-6.1):
    /// архівом `tar`, без `chats/` (DR-148).
    pub async fn fetch(&self, cache: &mc_valise::store::Store) -> Result<(), String> {
        let command = format!("cd {} && tar -cf - --exclude=./chats .", self.dir);
        let (archive, err, end) = self.machine.run(&command, None).await?;
        if end.code() != Some(0) {
            return Err(mc_session::remote::failure(&err, &end));
        }
        let cache = cache.clone();
        smol::unblock(move || cache.replace_with(archive)).await
    }

    /// Кеш `cache` — в оригінал, поверх того, що там є (VL-6.3, DR-148).
    pub async fn save(&self, cache: &mc_valise::store::Store) -> Result<(), String> {
        let cache = cache.clone();
        let archive = smol::unblock(move || cache.pack()).await?;
        let command = format!("cd {} && tar -xf -", self.dir);
        ok(self.machine.run(&command, Some(archive)).await?)
    }
}

fn ok((_, err, end): mc_session::remote::Ran) -> Result<(), String> {
    if end.code() == Some(0) {
        Ok(())
    } else {
        Err(mc_session::remote::failure(&err, &end))
    }
}

