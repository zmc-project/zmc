//! Проєкти у валізі (doc/SPEC-zmc.md §31 розділ 7): `projects.conf` —
//! рядок на проєкт (doc/SPEC-zmc.md §30.17 розділ 4). Chats Claude Code у валізі нема — вони на хості, у
//! самому Claude Code (doc/SPEC-zmc.md §31 CS-6.1).

use crate::Ini;

pub const PROJECTS: &str = "projects.conf";

/// Проєкт: назва, директорія (шлях VFS відносно табору), URL і назва одного
/// git remote — звідки директорію клонувати (doc/SPEC-zmc.md §30.17 розділ 4).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    pub dir: String,
    pub git: String,
    pub remote: String,
}

const PROJECT_SECTION: &str = "project:";

/// Директорія проєкту без кінцевого `/` (крім кореня): з ним каталог
/// панелі в самому корені проєкту не впізнавався (codeReview261006 WGF #89).
fn project_dir(dir: &str) -> String {
    let dir = dir.trim();
    let trimmed = dir.trim_end_matches('/');
    if trimmed.is_empty() && !dir.is_empty() { "/".to_string() } else { trimmed.to_string() }
}

/// Проєкти з `projects.conf`: рядок `назва; директорія; URL; назва remote`
/// (VL-4.1), поля — зліва направо, яких нема — порожні (VL-4.2). Файл старого
/// формату — секції `[project:НАЗВА]` з `dir` і `git` (VL-4.3).
pub fn parse_projects(text: &str) -> Vec<Project> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).peekable();
    if lines.peek().is_some_and(|line| line.starts_with('[')) {
        let ini = Ini::parse(text);
        return ini
            .section_names()
            .filter_map(|section| section.strip_prefix(PROJECT_SECTION).map(|name| (section, name)))
            .map(|(section, name)| Project {
                name: name.to_string(),
                dir: project_dir(ini.get(section, "dir").unwrap_or_default()),
                git: ini.get(section, "git").unwrap_or_default().to_string(),
                remote: String::new(),
            })
            .collect();
    }
    lines
        .filter_map(|line| {
            let mut fields = line.split(';').map(str::trim);
            let mut next = || fields.next().unwrap_or_default();
            let (name, dir, git, remote) = (next(), next(), next(), next());
            (!name.is_empty()).then(|| Project { name: name.to_string(), dir: project_dir(dir), git: git.to_string(), remote: remote.to_string() })
        })
        .collect()
}

pub fn render_projects(projects: &[Project]) -> String {
    projects.iter().map(|p| format!("{}; {}; {}; {}\n", p.name, p.dir, p.git, p.remote)).collect()
}

/// Зміна списку проєктів — поверх свіжого вмісту валізи, як hotlist (P-12.2).
#[derive(Clone, Debug)]
pub enum ProjectOp {
    /// Додати чи замінити проєкт; `old` — попередня назва (перейменування).
    Put { old: Option<String>, project: Project },
    Remove(String),
}

pub fn apply_project_op(projects: &mut Vec<Project>, op: &ProjectOp) {
    match op {
        ProjectOp::Put { old, project } => {
            let key = old.as_deref().unwrap_or(&project.name);
            match projects.iter_mut().find(|p| p.name == key) {
                Some(existing) => *existing = project.clone(),
                None => projects.push(project.clone()),
            }
        }
        ProjectOp::Remove(name) => projects.retain(|p| &p.name != name),
    }
}

/// Назва проєкту: не порожня, без `;` (роздільник полів, VL-4.2), `/`, `]` і
/// перенесень і не з `#` чи `[` на початку: рядок на `#` читається як
/// коментар, а на `[` першим — як файл старого формату (VL-4.2).
pub fn valid_project_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && !name.contains([';', '/', ']', '\n', '\0'])
        && !name.starts_with(['#', '['])
        && name != "."
        && name != ".."
}

/// Поле рядка `projects.conf` — каталог, URL, назва remote: без роздільника й
/// перенесень (VL-4.2).
pub fn valid_project_field(value: &str) -> bool {
    !value.contains([';', '\n', '\r', '\0'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn проєкти_туди_й_назад() {
        let text = "# мої проєкти\nzmc; /home/u/zmc/; git@x:zmc.git; forge\n\nempty; ; \nold; /a/b; git@x:b.git\n";
        let projects = parse_projects(text);
        assert_eq!(projects.len(), 3);
        assert_eq!(projects[0], Project { name: "zmc".into(), dir: "/home/u/zmc".into(), git: "git@x:zmc.git".into(), remote: "forge".into() });
        assert_eq!(projects[1], Project { name: "empty".into(), ..Default::default() });
        assert_eq!(projects[2].git, "git@x:b.git");
        assert_eq!(projects[2].remote, "", "у рядку на три поля назви remote нема");
        assert_eq!(parse_projects(&render_projects(&projects)), projects);
        assert!(valid_project_field("/a b"));
        assert!(!valid_project_field("/a;b"));
    }

    #[test]
    fn старий_формат_читається() {
        let projects = parse_projects("[project:zmc]\ndir=/home/u/zmc\ngit=g\nnote=x\n\n[project:empty]\n");
        assert_eq!(projects, vec![
            Project { name: "zmc".into(), dir: "/home/u/zmc".into(), git: "g".into(), ..Default::default() },
            Project { name: "empty".into(), ..Default::default() },
        ]);
    }

    #[test]
    fn перейменування() {
        let mut projects = parse_projects("a; /a; \n");
        let op = ProjectOp::Put { old: Some("a".into()), project: Project { name: "b".into(), dir: "/b".into(), ..Default::default() } };
        apply_project_op(&mut projects, &op);
        assert_eq!(projects[0].name, "b");
        apply_project_op(&mut projects, &ProjectOp::Remove("b".into()));
        assert!(projects.is_empty());
        assert!(!valid_project_name("a;b"));
        assert!(!valid_project_name("#todo"));
        assert!(!valid_project_name(" [x"));
    }
}
