@0xd1a6c2f0e4b37a91;
# Протокол Pult ↔ Opsbox (doc/SPEC-zmc.md §30, розділ 5).
#
# Pult викликає Opsbox; Opsbox викликає лише приймачі, які Pult йому передав
# (P-3.3, P-5.3). Шляхи ОС — байти (`Data`): імена файлів не зобов'язані бути
# UTF-8.

interface ByteSink {
  # Шматок потоку. Приймач дописує його одразу на вході у виклик (P-5.3).
  write @0 (chunk :Data) -> stream;
  # Кінець потоку; помилка тут означає, що дійшло не все. Запис файла
  # (`Files.write`, `Node.write`, `Node.rewrite`) ставить `attributes` після
  # закриття в порядку I-12.23 і відповідає звітом зі збоями атрибутів
  # (bigjob opsbox-protocol PT-6.16); решта приймачів атрибути ігнорує, а
  # звіт лишає порожнім. Відмовлений запис (право писати, FL-2.2) — помилка
  # першого `write` і звіт з `touched` = false. `count` — скільки байтів
  # клієнт послав `write`: приймач запису чекає, доки дійдуть усі, бо виклики
  # до приймача, якого ще нема (конвеєр, PT-6.18), Cap'n Proto може віддати
  # не по порядку; 0 — не чекати.
  end @1 (attributes :Attributes, count :UInt64) -> (result :WriteResult);
  # Потік кинуто (скасовано, джерело не читається, запис збоїть): ціль не
  # дописується як повна. Звіт — у якому стані її лишено.
  abort @2 () -> (result :WriteResult);
}

# Звіт запису файла на хості (SPEC §45.2, FL-2.3).
struct WriteResult {
  # Ціль відкрито на запис: збій далі лишив її недописаною.
  touched @0 :Bool;
  written @1 :UInt64;
  # Порожнє — успіх.
  error @2 :Error;
  # Append відкрив ціль: що в ній було до запису (R-01); порожнє — ні.
  appended @3 :Anchor;
  # Атрибути з `end`, що не стали (PT-6.16); порожньо — усі задані стали.
  attributes @4 :List(AttributeFailure);
}

# Атрибути одним викликом (PT-6.15): власник, права, часи — у порядку
# I-12.23; кожне поле — лише з ознакою «задано». Права — парою масок:
# нові `(старі & modeAnd) | modeOr` (`mc/src/filemanager/chmod.c:437-438`),
# точні права — `modeAnd` 0.
struct Attributes {
  uid @0 :UInt32;
  hasUid @1 :Bool;
  gid @2 :UInt32;
  hasGid @3 :Bool;
  modeAnd @4 :UInt32;
  modeOr @5 :UInt32;
  hasMode @6 :Bool;
  atime @7 :Int64;
  atimeNsec @8 :UInt32;
  mtime @9 :Int64;
  mtimeNsec @10 :UInt32;
  hasTimes @11 :Bool;
}

enum AttributeStep { owner @0; mode @1; times @2; }

# Крок атрибутів, що не вдався; решта кроків однаково пробувались (VO-5.8).
struct AttributeFailure {
  step @0 :AttributeStep;
  error @1 :Error;
}

# Відповідь `Node.setAttributes`: дані вузла після кроків і збої кроків.
struct AttributesSet {
  meta @0 :Meta;
  failures @1 :List(AttributeFailure);
}

# Початок запису (PT-6.16): з якого місця джерела слати — для Resume
# довжина цілі, інакше 0.
struct WriteStart {
  offset @0 :UInt64;
}

# Ціль дописування до запису (`mc_vfs::Anchor`): розмір і тотожність з
# дескриптора, у який дописано.
struct Anchor {
  size @0 :UInt64;
  # Тотожність відома (`dev`, `ino`).
  identified @1 :Bool;
  dev @2 :UInt64;
  ino @3 :UInt64;
}

# Як писати в наявну ціль (`mc_vfs::WriteMode`).
enum WriteMode {
  replace @0;
  append @1;
  # Докачати: джерело — від довжини цілі (`WriteStart.offset`).
  resume @2;
  # Нова ціль: ім'я вже зайняте — відмова `alreadyExists`, наявного не
  # чіпає (`O_EXCL`; ціль у каталозі, який створила операція).
  create @3;
}

# Помилка виклику (P-5.6): вид — як `mc_vfs::VfsError`.
struct Error {
  kind @0 :ErrorKind;
  message @1 :Text;
  # Для `tooLarge`: розмір файла в байтах (PT-2.36).
  size @2 :UInt64;
}

enum ErrorKind {
  notFound @0;
  permissionDenied @1;
  notADirectory @2;
  alreadyExists @3;
  crossDevice @4;
  unsupported @5;
  connect @6;
  io @7;
  protocol @8;
  cancelled @9;
  # З'єднання з хостом скінчилось (SPEC transitions TS-9.2).
  lost @10;
  # Службовий процес сесії (Parent shell, Runner) не стартував; причина — у
  # тексті (bigjob opsbox-protocol PT-4.1, PT-4.5).
  notStarted @11;
  # Шлях об'єкта називає вже іншу сутність (PT-2.34): дію не зроблено.
  changed @12;
  # Файл більший за межу, яку дав клієнт; розмір — у `Error.size` (PT-5.9).
  tooLarge @13;
  # Chat відкритий у Claude Code (PT-6.28).
  live @14;
  # Підключенню потрібна людина, а питати було нікого (`mc_vfs::ssh`).
  connectAsks @15;
}

# Результат виклику: значення або помилка (P-5.6).
struct Result(T) {
  union {
    ok @0 :T;
    err @1 :Error;
  }
}

struct Void {}

# Ключ запиту (PT-2.13): ідентичність запиту, що створює видимий об'єкт сесії
# (`Runner.run`, `Shells.open`, `Shell.command`, `Operations.copy`, `delete`).
# `window` — номер вікна, той самий, що в `takeSession`; `number` — лічильник
# процесу клієнта. `window` 0 — ключа нема.
struct RequestKey {
  window @0 :UInt64;
  number @1 :UInt64;
}

# Число як результат (`Result(T)` приймає лише вказівникові типи).
struct Count {
  value @0 :UInt64;
}

struct Free {
  avail @0 :UInt64;
  total @1 :UInt64;
}

# Номер і ім'я користувача чи групи з таблиць хоста.
struct IdName {
  id @0 :UInt32;
  name @1 :Text;
}

# Що Opsbox знає про свій хост: підписи, домівка, таблиці власників і
# права поточного користувача — усе, для чого Pult інакше читав би свою
# машину (Відповіді 2.3).
struct HostInfo {
  user @0 :Text;
  hostname @1 :Text;
  home @2 :Data;
  uid @3 :UInt32;
  euid @4 :UInt32;
  # Групи процесу разом з effective gid (`getgroups`, `getegid`).
  groups @5 :List(UInt32);
  users @6 :List(IdName);
  groupNames @7 :List(IdName);
  # Домівка з розкритими симлінками: шлях панелі канонізований.
  homeReal @8 :Data;
  # Оточення Opsbox: `$ЗМІННІ` у `cd` розгортаються оточенням хоста.
  env @9 :List(EnvVar);
  # Ключ машини (`/etc/machine-id`); порожній — нема (bigjob entities EN-7.1).
  machineId @10 :Text;
}

struct EnvVar {
  name @0 :Text;
  value @1 :Text;
}

# --- Шляхи й записи (mc_vfs) -----------------------------------------------

struct Server {
  user @0 :Text;
  hasUser @1 :Bool;
  host @2 :Text;
  # 0 — порт не задано.
  port @3 :UInt16;
}

struct VfsPath {
  union {
    local @0 :Data;
    archive :group {
      file @1 :VfsPath;
      inner @2 :Text;
    }
    sftp :group {
      server @3 :Server;
      path @4 :Text;
    }
    # Хост з Opsbox (`ops://`, SPEC розділ 14).
    ops :group {
      server @5 :Server;
      path @6 :Text;
    }
    # Markdown-документ як каталог розділів (SPEC §21, mdfs).
    markdown :group {
      file @7 :VfsPath;
      inner @8 :Text;
    }
  }
}

# Місце документа (SPEC transitions TS-9.1): файл чи документ без імені —
# окремим видом, а не порожнім шляхом.
struct DocPlace {
  union {
    path @0 :VfsPath;
    unnamed @1 :Void;
  }
}

enum FileType {
  dir @0;
  file @1;
  symlink @2;
  fifo @3;
  socket @4;
  blockDev @5;
  charDev @6;
}

struct Meta {
  fileType @0 :FileType;
  size @1 :UInt64;
  mode @2 :UInt32;
  nlink @3 :UInt64;
  uid @4 :UInt32;
  gid @5 :UInt32;
  user @6 :Text;
  hasUser @7 :Bool;
  group @8 :Text;
  hasGroup @9 :Bool;
  mtime @10 :Int64;
  atime @11 :Int64;
  ctime @12 :Int64;
  inode @13 :UInt64;
  # Пристрій і номер спецфайла, наносекунди часів (SPEC §39, VO-2.2).
  dev @14 :UInt64;
  rdev @15 :UInt64;
  atimeNsec @16 :UInt32;
  mtimeNsec @17 :UInt32;
}

struct DirEntry {
  name @0 :Data;
  meta @1 :Meta;
  linkTarget @2 :Data;
  hasLinkTarget @3 :Bool;
  linkIsDir @4 :Bool;
  staleLink @5 :Bool;
  # Симлінк на виконуваний (`if_link_is_exe` MC).
  linkIsExe @6 :Bool;
}

# Позиція у файлі з виводу `grep -n` чи компілятора (CX-5.1).
struct Position {
  line @0 :UInt32;
  column @1 :UInt32;
  hasColumn @2 :Bool;
  text @3 :Text;
}

# Запис панелізованого списку: `entry.name` — шлях від кореня списку.
struct PanelItem {
  entry @0 :DirEntry;
  position @1 :Position;
  hasPosition @2 :Bool;
}

# Режим Info панелі (`info_show_info`, `info.c`): те, чого нема в записі
# каталогу, — блоки, атрибути ext2, файлова система під файлом.
struct PathInfo {
  dev @0 :UInt64;
  ino @1 :UInt64;
  blocks @2 :UInt64;
  # Атрибути `chattr` рядком MC (`chattr_fill_str`); нема — `hasAttrs` false.
  attrs @3 :Text;
  hasAttrs @4 :Bool;
  # Файлова система (`my_statfs`): точка монтування, пристрій, тип і номер
  # пристрою монтування; місце в КіБ, вузли.
  hasFs @5 :Bool;
  mountPoint @6 :Text;
  device @7 :Text;
  fsType @8 :Text;
  fsDev @9 :UInt64;
  availKib @10 :UInt64;
  totalKib @11 :UInt64;
  freeNodes @12 :UInt64;
  nodes @13 :UInt64;
}

# Ім'я запису панелізованого списку для перечитування.
struct PanelName {
  name @0 :Data;
  position @1 :Position;
  hasPosition @2 :Bool;
}

# Відповідь панелізації (PT-6.9): корінь списку й записи.
struct Panelized {
  root @0 :VfsPath;
  items @1 :List(PanelItem);
}

# Перечитані записи панелізованого списку (PT-6.9).
struct PanelItems {
  items @0 :List(PanelItem);
}

# Вивід команди, запущеної на хості (`sh -c`).
struct Captured {
  stdout @0 :Data;
  stderr @1 :Data;
  # Код виходу; `hasCode` = false — процес убито сигналом.
  code @2 :Int32;
  hasCode @3 :Bool;
}

# Прочитаний каталог панелі (P-6.1).
struct Listing {
  # Шлях, яким каталог прочитано: канонізований.
  path @0 :VfsPath;
  entries @1 :List(DirEntry);
  # stat `..` для колонки дати; лише для локального каталогу.
  parent @2 :Meta;
  hasParent @3 :Bool;
  freeAvail @4 :UInt64;
  freeTotal @5 :UInt64;
  hasFree @6 :Bool;
  # Чому показано не все (ліміти архіву, I-21.19).
  notice @7 :Text;
}

# Початок файла для переглядача (P-6.2): з нього Pult вибирає режим показу.
struct Probe {
  size @0 :UInt64;
  # Перша сторінка файла (`mc_viewer::PAGE`) — або весь уміст файла без
  # розміру (`/proc`), тоді `whole`.
  head @1 :Data;
  whole @2 :Bool;
  mtime @3 :Int64;
  # Файла нема (новий) чи пункт без імені: шматок порожній, а `size` — 0
  # (SPEC instant-open FO-7.1). Показ (F3) — «No such file», редактор
  # (F4) — новий файл, як `edit_load_file` у MC.
  missing @4 :Bool;
}

# Локальна копія файла з архіву чи сервера на хості Opsbox.
# Налаштування пошуку `mc_search` (`mc_viewer::search::SearchOptions`).
struct SearchOptions {
  kind @0 :UInt8;
  checks @1 :List(Bool);
}

# Знайдене місце у файлі.
struct Found {
  start @0 :UInt64;
  end @1 :UInt64;
  found @2 :Bool;
}

# --- Редактор (P-6.3) --------------------------------------------------------
# Основна копія буфера — в Opsbox (буфер крейта `text`), у Pult — репліка.
# Правки ходять операціями CRDT: копії сходяться в той самий текст.

# Відмітка часу Лампорта однієї репліки.
struct Stamp {
  replica @0 :UInt16;
  value @1 :UInt32;
}

struct TextRange {
  start @0 :UInt64;
  end @1 :UInt64;
}

struct UndoCount {
  replica @0 :UInt16;
  value @1 :UInt32;
  count @2 :UInt32;
}

# Операція `text::Operation`.
struct TextOp {
  replica @0 :UInt16;
  lamport @1 :UInt32;
  # Версія, яку бачила репліка (`clock::Global`).
  version @2 :List(Stamp);
  union {
    edit :group {
      ranges @3 :List(TextRange);
      newText @4 :List(Text);
    }
    undo :group {
      counts @5 :List(UndoCount);
    }
  }
  # Мітка кроку Undo (bigjob doc-journal DJ-2.1): номер транзакції Zed
  # правки Pult; репліка — `replica`. Лише в `Document.edit`.
  step @6 :UInt64;
}

# Переноси рядків файла: LF, CR LF, одиночний CR.
enum LineBreaks {
  unix @0;
  windows @1;
  mac @2;
}

enum SaveMode {
  quick @0;
  safe @1;
  backup @2;
}

struct SaveOptions {
  # Застарілі, ігноруються: запис файла людини один — на місці (SPEC §45.2).
  mode @0 :SaveMode;
  backupExtension @1 :Text;
  askDetach @2 :Bool;
  # Звіряти час зміни файла з тим, яким його прочитано.
  checkModified @3 :Bool;
}

# Що вийшло із запису.
struct Saved {
  union {
    # Записано; час зміни файла.
    saved @0 :Int64;
    # Save As у файл, відкритий іншим документом без правок: вміст записано
    # туди, і екран має стати екраном того документа (SPEC §45.4). Стан —
    # репліка того документа для пункту екрана (PT-5.12): текст — потоком у
    # `text` виклику `saveAs`, знімок — першою подією його `listener`.
    joined @1 :DocumentState;
    # «The file has been modified in the meantime. Save anyway?»
    modified @2 :Void;
  }
  # Пункти цієї сесії, зняті записом: Save As перевів пункт на місце, де вже
  # стояв інший пункт сесії, і той знято (EK-1.3). Вікно закриває їхні екрани
  # за номером. Запис на своє місце — порожньо.
  dropped @3 :List(UInt64);
}

# Відкритий документ (P-6.3). Правки й запис — методи одного об'єкта:
# Cap'n Proto тримає порядок викликів, `edit` — потік, тож пізніший виклик
# не обжене правок, що ще в дорозі. Записи (`save`, `saveAs`, `setCharset`,
# `setLineBreaks`) Opsbox виконує по одному в порядку надходження, і знімок
# тексту запис бере, коли настав його хід (PT-5.3): записується рівно той
# текст, який бачила людина.
interface Document {
  edit @0 (ops :List(TextOp)) -> stream;
  save @1 (options :SaveOptions) -> (result :Result(Saved));
  # «Save As» з переносами `lineBreaks` (0 — як були, 1 — LF, 2 — CR LF, 3 — CR).
  # `listener` і `text` — для репліки документа, у який запис уллється
  # (`Saved.joined`, PT-5.12); інакше не вживаються.
  saveAs @2 (path :VfsPath, lineBreaks :UInt8, options :SaveOptions, listener :DocumentListener, text :ByteSink)
    -> (result :Result(Saved));
  # Кодова сторінка файла відтепер ("" — UTF-8); текст міняють правки.
  # Незмінений документ — той самий файл, прочитаний новою сторінкою.
  # Невідома назва чи байти, що новою сторінкою не складаються, — помилка,
  # і формат документа лишається тим самим.
  setCharset @3 (name :Text) -> (result :Result(Void));
  # Переноси для наступних записів.
  setLineBreaks @4 (lineBreaks :UInt8) -> ();
  # Undo (Redo — `redo`) історії документа (DJ-3.2): правки — іншим
  # реплікам подією `ops`, цій — у відповіді, з місцем курсора; `done` —
  # було що скасовувати.
  undo @5 (redo :Bool) -> (ops :List(TextOp), cursor :UInt64, done :Bool);
}

# Приймач документа в Pult: правки інших реплік і події файла.
interface DocumentListener {
  ops @0 (ops :List(TextOp)) -> stream;
  # Знімок — першою подією після відкриття чи підключення (bigjob entities
  # EN-9.1): стан репліки, правки, яких копія Pult ще не бачила, і версія
  # основної копії (свої правки, яких у ній нема, Pult дошле).
  snapshot @1 (state :ReplicaState, ops :List(TextOp), version :List(Stamp)) -> ();
  # Стан репліки змінився (запис, Save As, формат, нечитна зміна на диску).
  state @2 (state :ReplicaState) -> ();
}

# Стан репліки документа — одна структура (EN-9.1).
struct ReplicaState {
  # Місце документа: Save As, що завершився під час обриву, його змінив
  # (OP-3.7).
  path @0 :DocPlace;
  # Місце дає запис (SPEC §45.4, OP-3.4).
  writable @1 :Bool;
  # Зміна на диску не читається текстом документа — причина; порожньо —
  # читається (OP-3.2).
  unreadable @2 :Text;
  # Формат, яким документ пишеться (archReview261011 §9.6); "" — UTF-8.
  lineBreaks @3 :LineBreaks;
  charset @4 :Text;
  # Збережена версія і час зміни файла, яким його прочитано чи записано;
  # 0 — файла ще нема.
  saved @5 :List(Stamp);
  mtime @6 :Int64;
  # Буфер стоїть ще й в інших пунктах списків сесій (bigjob screen-cache
  # EK-2.1): закриття пункту його не закриває й про незбережене не питає.
  shared @7 :Bool;
}

# Стан документа для нової репліки.
struct DocumentState {
  document @0 :Document;
  replica @1 :UInt16;
  bufferId @2 :UInt64;
  # Розмір файла пункту в мить відкриття; файла ще нема — 0 (PT-5.8).
  size @3 :UInt64;
  # Позиція у файлі з `filepos` Opsbox (PT-5.11); не задана — позиції нема
  # (безіменний пункт, файл без запису).
  pos @4 :FilePos;
}

# Файл пункту для перегляду (`Entry.view`, PT-5.10): початок файла й позиція
# з `filepos`; позиція не задана — її нема.
struct Viewed {
  probe @0 :Probe;
  pos @1 :FilePos;
  # Файл має буфер у таборі: `ViewFile` — над знімком його тексту, з
  # незбереженими правками (SPEC instant-open FO-2.7, FO-11.2); Pult вантажить
  # репліку (FO-8.3).
  buffered @2 :Bool;
  # У буфері є незбережене: «M» перегляду над знімком (SPEC instant-open
  # FO-4.4) — ознака документа, а не буфера вигляду.
  modified @3 :Bool;
  # Сторінка документа (`buffered`): знімок у ній закодовано, і вікно над
  # ним декодується нею, а не сторінкою, яку дав би його текст (SPEC
  # instant-open FO-2.3, FO-11.2); порожня — UTF-8.
  codepage @4 :Text;
}

# Як показано файл пункту списку сесії (bigjob screen-cache EK-1.2).
enum EntryHow {
  edit @0;
  view @1;
  raw @2;
}

# Пункт списку відкритих файлів сесії (EK-2.1).
struct EntryInfo {
  entry @0 :UInt64;
  place @1 :DocPlace;
  how @2 :EntryHow;
  # Буфер пункту змінений.
  dirty @3 :Bool;
  # Скільки ще пунктів (усіх сесій табору) стоїть у буфері: лічильник буфера
  # мінус цей пункт; 0 — і в пункту без буфера.
  others @4 :UInt32;
}

# --- Файлові операції (P-6.5) ------------------------------------------------

enum CopyMode {
  copy @0;
  move @1;
}

struct CopyOptions {
  followLinks @0 :Bool;
  preserve @1 :Bool;
  diveIntoExisting @2 :Bool;
  shellPatterns @3 :Bool;
  stableSymlinks @4 :Bool;
  skipZeroLength @5 :Bool;
  cloning @6 :Bool;
  preallocate @7 :Bool;
  # Питати «File exists» (`confirmation.conf overwrite`); ні — заміна мовчки.
  confirmOverwrite @8 :Bool;
}

struct FileInfo {
  path @0 :Data;
  size @1 :UInt64;
  mtime @2 :Int64;
  isDir @3 :Bool;
}

# Хід операції (`mc_fileops::Progress`).
struct Progress {
  union {
    total @0 :UInt64;
    totalBytes @1 :UInt64;
    started :group {
      source @2 :Data;
      target @3 :Data;
      bytes @4 :UInt64;
    }
    bytes :group {
      file @5 :UInt64;
      overall @6 :UInt64;
    }
    item :group {
      path @7 :Data;
      done @8 :UInt64;
    }
    failed :group {
      path @9 :Data;
      error @10 :Text;
    }
    # Кінець: помилки й «перервано» — підсумок рушія, а не прапорець вікна;
    # `skipped` — якийсь запис свідомо пропущено: позначки лишаються (TA-5.3).
    finished :group {
      errors @11 :UInt64;
      aborted @12 :Bool;
      skipped @13 :Bool;
    }
  }
}

enum Overwrite {
  yes @0;
  no @1;
  append @2;
  reget @3;
  all @4;
  older @5;
  none @6;
  smaller @7;
  sizeDiffers @8;
  abort @9;
}

enum OnError {
  retry @0;
  skip @1;
  ignoreAll @2;
  abort @3;
}

enum Recursive {
  yes @0;
  no @1;
  all @2;
  none @3;
  abort @4;
}

# Приймач операції в Pult: хід і питання до людини (`mc_fileops::Request`).
# Питання — об'єкт операції з номером `request` (SPEC transitions TS-1):
# той самий номер на новому приймачі — те саме питання, повторене знімком.
# `answered = false` — вікно відповіді не дало (діалог знято ззовні): Opsbox
# лишає питання відкритим, і воно чекає наступного приймача.
interface OperationSink {
  progress @0 (event :Progress) -> stream;
  conflict @1 (source :FileInfo, target :FileInfo, request :UInt64) -> (overwrite :Overwrite, skipZeroLength :Bool, answered :Bool);
  error @2 (text :Text, request :UInt64) -> (answer :OnError, answered :Bool);
  recursive @3 (path :Data, request :UInt64) -> (answer :Recursive, answered :Bool);
  # Питання задачі (SPEC §45.3): `kind` — 0 «Incomplete file», 1 «ціль лише
  # для читання», 2 — помилка лише з Skip і Abort; відповідь — номер кнопки,
  # -1 — нема відповіді.
  query @4 (kind :UInt8, text :Text, request :UInt64) -> (answer :Int32, answered :Bool);
  # Питання `request` закрито не відповіддю цього приймача: відповіло інше
  # вікно, операцію скасовано чи вона скінчилась.
  closed @5 (request :UInt64) -> ();
}

# Операція, що виконується в Opsbox: кнопки вікна прогресу (I-12.15).
interface Operation {
  cancel @0 () -> ();
  skip @1 () -> ();
  suspend @2 (on :Bool) -> ();
  # Підсумок скінченої операції застосовано: Opsbox його забуває (§0.4,
  # п. 5; PT-6.27). Операції, що йде, і пошуку чи порівнянню — нічого.
  forget @3 () -> ();
}

# Питання `ssh` табору до людини (P-5.4).
interface Asker {
  # `prompt` — як його склав `ssh`; `confirm` — відповідь «так» чи «ні»
  # (незнайомий ключ машини), а не таємниця. `refused` — людина відмовилась.
  ask @0 (prompt :Text, confirm :Bool) -> (answer :Text, refused :Bool);
}

# Приймач змін каталогу панелі (P-6.1).
interface DirListener {
  changed @0 () -> ();
  # Стеженню кінець (PT-6.8): каталог видалено чи переміщено, або стеження
  # не вдалося поставити; далі подій нема, `changed` на ці причини не шлеться.
  gone @1 () -> ();
}

# Стеження триває, поки Pult тримає цей об'єкт.
interface Watch {}

# --- Термінал (P-6.4) --------------------------------------------------------

# --- Claude Code (doc/SPEC-zmc.md §31) -------------------
# Агент — `claude` на Run screen (chat screen, CS-4.1, SH-14.4); табір лише знає, що Claude Code має на
# хості, і переносить chats за проєктом (CS-7).

# Chat термінального Claude Code на хості (DR-129); `chat` — його об'єкт
# (PT-6.28).
struct ClaudeChat {
  session @0 :Text;
  title @1 :Text;
  updated @2 :UInt64;
  chat @3 :Chat;
}

# Chat Claude Code, знайдений `Claude.chats` (PT-6.28): тримає свій
# транскрипт. Обидві дії в мить дії дивляться в реєстр живих сесій Claude
# Code на хості й відкритий chat відмовляють видом `live`. Об'єкт з'єднання.
interface Chat {
  # Старі знімки з транскрипту (CS-5.7); `dryRun` — лише порахувати, файл
  # не змінюється.
  strip @0 (dryRun :Bool) -> (result :Result(ClaudeStripped));
  # Прибрати chat з Claude Code на хості (F8 у діалозі chats, §31.5).
  delete @1 () -> (result :Result(Void));
}

struct ClaudeLive {
  session @0 :Text;
  cwd @1 :Data;
  pid @2 :UInt32;
}

struct ClaudeStripped {
  removed @0 :UInt32;
  before @1 :UInt64;
  after @2 :UInt64;
}


# --- Runner (SPEC §37 SH-12) ------------------------------------
# Кожна команда — окремий Run: форк Parent shell сесії у своєму терміналі
# (shell-layer SL-11). Opsbox знає факти, Pult вирішує, що показати (SH-2).

interface RunnerSink {
  # Файл історії bash валізи переписано: рядки від старих до нових.
  history @0 (lines :List(Text)) -> ();
  # Бюджет Runs (SH-4.8) забув ці скінчені Runs: їхніх логів більше нема, і
  # вікно прибирає їх зі свого списку (archReview261011 §9.8).
  forgotten @1 (ids :List(UInt64)) -> ();
}

# Звідки Run (SH-4.1); `clone` — клон проєкту (shell-layer SL-10.3).
enum Origin { prompt @0; enterOnFile @1; fileAction @2; userMenu @3; chat @4; clone @5; }

struct Rgb { r @0 :UInt8; g @1 :UInt8; b @2 :UInt8; }

# Палітра теми Pult: 16 кольорів, передній план і тло — для відповідей
# програмам на OSC 4/10/11.
struct Palette { colors @0 :List(Rgb); fg @1 :Rgb; bg @2 :Rgb; }

interface Runner {
  # Запустити рядок `cmd` у каталозі `dir`. `cols`×`rows` — розмір Run
  # screen; `prompt` — рядок запрошення в мить Enter (Runs);
  # `logExceptions` — програми, вивід яких Runs не зберігає (SH-9.4):
  # розпізнає Opsbox, а `keepOutput` у відповіді — що вийшло. Parent не
  # стартував — `notStarted` (PT-4.1). `key` — ключ запиту (PT-2.13): повтор
  # ключа, який Opsbox уже бачив, віддає той самий Run новому приймачу (PT-4.2).
  # Копії вікна `copies` переходять до Run (PT-4.11): копія іншої сесії, не
  # цього Opsbox чи вже не вікна — відмова `notFound`, відмова в параметрі —
  # її помилка (PT-2.35); Run тоді не стартує.
  run @0 (cmd :Text, dir :Data, origin :Origin,
          keepOutput :Bool, cols :UInt16, rows :UInt16, palette :Palette,
          sink :RunSink, prompt :Text,
          logExceptions :List(Text), chat :Text, copies :List(Copy),
          key :RequestKey)
      -> (result :Result(StartedRun));
  # Усі Runs сесії: Runs, закриття сесії, підхоплення.
  list @1 () -> (runs :List(RunInfo));
  # Run `id` — новому приймачу (після обриву).
  get @2 (id :UInt64, sink :RunSink) -> (result :Result(RunRef));
  # Доповнення рядка (SH-7.2): `cursor` — у знаках; відповідь — поля через
  # NUL. Parent не стартував — `notStarted` (PT-4.1).
  complete @3 (line :Text, cursor :UInt32, dir :Data) -> (result :Result(Data));
  # Пошук у виводі Runs (SH-9.7) від рядка `fromLine` Run `fromRun`.
  search @4 (text :Text, fromRun :UInt64, fromLine :UInt32) -> (run :UInt64, line :UInt32, found :Bool);
  # Скалярні змінні Parent shell — середовище хоста для `$X` у Pult
  # (SPEC §43.4): однаково в Prompt і в діалогах. Parent не стартував —
  # `notStarted`, не відповів — `io` (PT-4.1).
  environment @5 () -> (result :Result(Environment));
  # Розбір рядка з Prompt (shell-layer SL-5.6, prompt-commitment PC-4):
  # розширення історії й повнота — від bash Parent. Parent не стартував —
  # `notStarted` (PT-4.1).
  parse @6 (line :Text) -> (result :Result(Parsed));
  # Runs закрито (SL-10.2): Run'ам, що працюють, — SIGHUP, скінчені — забуто;
  # `keep` — Run'и не з Prompt, що працюють: їх закриття Runs не чіпає
  # (SL-10.3).
  closeRuns @7 (keep :List(UInt64)) -> ();
  # Скінчені Run'и `ids` вікно відпустило (SL-10.3: Runs закритий) — забути
  # разом із файлами виводу.
  forget @8 (ids :List(UInt64)) -> ();
  # Новий бюджет виводу Runs (SH-4.8, RM-2.4): людина змінила `log_size`;
  # понад нього найстаріші скінчені Runs забуваються одразу.
  setLogLimit @9 (logLimit :UInt64) -> ();
}

# Запущений Run (OP-8.10: помилка запуску — структурна, у `Result`).
struct StartedRun {
  run @0 :Run;
  id @1 :UInt64;
  keepOutput @2 :Bool;
}

struct RunRef {
  run @0 :Run;
}

# Змінні Parent shell (`Runner.environment`).
struct Environment {
  vars @0 :List(EnvVar);
}

# Розбір рядка (`Runner.parse`, PC-4.2): `line` — рядок після розширення
# історії; `print` — `:p`, лише показати; непорожній `failure` — розширення
# не вдалось, текст bash (решта тоді не має значення).
struct Parsed {
  complete @0 :Bool;
  line @1 :Text;
  print @2 :Bool;
  failure @3 :Text;
}

# Відповідь командного приймача Pult.
struct CommandReply {
  status @0 :UInt8;
  message @1 :Text;
  items @2 :List(Text);
  # `Get … local` (SPEC transitions TS-3.5): місця, які Opsbox копіює для
  # Run, що кличе; шляхи копій стають `items` у тому самому порядку.
  local @3 :List(VfsPath);
}

struct ClaudeSessions {
  sessions @0 :List(Text);
}

struct ClaudeChats {
  chats @0 :List(ClaudeChat);
}

# Сигнал Run чи Shell. `interrupt`, `quit`, `suspend` — Ctrl+C, Ctrl+\,
# Ctrl+Z за правилом драйвера термінала (PT-2.39): сигнали ввімкнено
# (`ISIG`) — сигнал групі переднього плану й непрочитаний ввід геть; вимкнено
# (сирий режим) — байт клавіші програмі. `terminate`, `kill` — сигнал групі.
enum Signal { interrupt @0; terminate @1; kill @2; quit @3; suspend @4; }

# Ввід термінала — потік (PT-2.38): порядок і зворотний тиск тримає Cap'n
# Proto; запис чекає, поки програма не читає і pty повний. Керування (сигнал,
# розмір, закриття) — методи власника вводу, поза потоком.
interface Input {
  # Клавіші, вставка, відповідь на питання — програмі.
  write @0 (data :Data) -> stream;
  # Ctrl+D: кінець вводу (байт 0x04 у pty).
  eof @1 () -> ();
}

interface Run {
  # Ввід програмі — об'єкт-потік (PT-2.38).
  input @0 () -> (input :Input);
  signal @1 (sig :Signal) -> ();
  resize @2 (cols :UInt16, rows :UInt16) -> ();
  # Полотно Run screen; перший кадр — повний.
  attach @3 (sink :ScreenSink, palette :Palette) -> ();
  # Полотно закрито, Run працює далі.
  release @4 () -> ();
  # Логічні рядки виводу з SGR (SH-4.7) з номерами `from..from + count`, що
  # ще є: `first..end` — номери, що є; перший повернутий — `max(from, first)`.
  # Поки Run працює, номери — наскрізні емулятора; скінчений — рядки файла
  # виводу від 0, і знімок полотна — у тих самих номерах (DR-431).
  lines @5 (from :UInt64, count :UInt32) -> (lines :List(Data), first :UInt64, end :UInt64);
  # Нова мітка chat (`RunInfo.chat`): проєкт chat перейменовано (PJ-1.4).
  relabel @6 (chat :Text) -> ();
}

interface RunSink {
  # `log` — файл виводу Run на хості (Viewer, SH-9.8).
  started @0 (pid :UInt32, startedAt :Int64, log :Data) -> ();
  # Програма забрала весь екран чи відпустила (альтернативний екран).
  screen @1 (full :Bool, seq :UInt64) -> ();
  # Run чекає вводу (SH-8.8, SL-11.4): рядок курсора; секрет — без відлуння.
  waiting @2 (question :Text, hasQuestion :Bool, secret :Bool) -> ();
  answered @3 () -> ();
  # Кінець: код, час, рядків виводу, процеси, що лишились.
  # `seq` — номер стану terminal Run (NF-2.4), як у подіях Shell.
  finished @4 (exit :Int32, endedAt :Int64, lines :UInt32, leftovers :List(UInt32), seq :UInt64) -> ();
  # Копії Run повернуто на місце на кінці процесу; невдалі — тут (EN-4.4).
  # Новий приймач отримує їх знімком, доки Run не забуто.
  copiesReturned @5 (failures :List(CopyFailure)) -> ();
  # На Ctl-z програма віддала термінал; Opsbox її вже розбудив (SH-4.10).
  suspended @6 () -> ();
}

enum RunState { running @0; waiting @1; reading @2; finished @3; }

struct RunInfo {
  id @0 :UInt64;
  cmd @1 :Text;
  dir @2 :Data;
  origin @3 :Origin;
  prompt @4 :Text;
  startedAt @5 :Int64;
  # 0 — ще працює.
  endedAt @6 :Int64;
  exit @7 :Int32;
  state @8 :RunState;
  lines @9 :UInt32;
  keepOutput @10 :Bool;
  # Правило «кадр»: у Runs лише рядок команди (SH-9.3).
  dropped @11 :Bool;
  log @12 :Data;
  # Chat Claude Code, якщо Run — він: мітка Pult, Opsbox її лише зберігає й
  # віддає, щоб вікно, що підхопило сесію, знало chat (archReview261011
  # §9.7). Порожньо — не chat.
  chat @13 :Text;
  # Ключ запиту `run` (PT-2.13): запуск, що чекає, знаходить за ним свій Run.
  key @14 :RequestKey;
  # Змінене без вікна (S-2.4): у chat без вікна закінчився хід. Знімається,
  # коли його віддано.
  changed @15 :Bool;
}

# --- Shells (shell-layer SL-3, SL-4, SL-15.1) ---------------------------------
# Shell — інтерактивний bash у своєму терміналі в Opsbox (SL-3.1). Стан веде
# Opsbox за мітками OSC 133 (SL-3.4); команди й запити йдуть мостом у живий
# bash (SL-4). Вивід живе лише в емуляторі (SL-3.7).

interface Shells {
  # Новий Shell у каталозі `dir` розміром `cols`×`rows`; `sink` — його події.
  # Помилка запуску — полем `result`: bash нема (exec не вдався) — `notFound`
  # (PT-3.1), емулятор міток не вміє (SL-2.3) — `io`. `key` — ключ запиту
  # (PT-2.13): повтор віддає той самий Shell новому приймачу.
  open @0 (dir :Data, cols :UInt16, rows :UInt16, palette :Palette, sink :ShellSink, key :RequestKey) -> (result :Result(StartedShell));
  # Усі Shells сесії: підхоплення, повернення після обриву (SL-14.1).
  list @1 () -> (shells :List(ShellInfo));
  # Shell `id` — новому приймачу подій; знімок стану — одразу (PT-3.14).
  get @2 (id :UInt64, sink :ShellSink) -> (result :Result(ShellRef));
}

struct StartedShell {
  shell @0 :Shell;
  id @1 :UInt64;
}

struct ShellRef {
  shell @0 :Shell;
}

# Стан запрошення (PT-3.2): рядок і стовпець мітки `B`, наскрізний логічний
# рядок, каталог bash — логічний `$PWD` (PT-3.10).
struct PromptState {
  row @0 :UInt16;
  col @1 :UInt16;
  line @2 :UInt64;
  cwd @3 :Data;
  # Номер стану terminal, на якому Opsbox побачив запрошення (NF-2.4); 0 —
  # не відомо.
  seq @4 :UInt64;
}

# Чому міст не виконав виклику (PT-2.9): `busy` — Shell виконує команду
# людини; `gone` — Shell не стартував чи вийшов; `noAnswer` — bash не дав
# відповіді за межу часу мосту; `unknown` — невідомий вид запиту.
# `noDir` — каталог `hide` не відкрився чи він не локальний каталог хоста
# (PT-3.24).
enum ShellRefusal { busy @0; gone @1; noAnswer @2; unknown @3; noDir @4; }

# Відповідь `command` (PT-3.2, PT-3.26) — у кінці ходу.
struct ShellCommandReply {
  union {
    # Команда пішла (мітка `C`): її номер у межах Shell (PT-2.11).
    started @0 :UInt64;
    # Bash нічого не виконав (коментар, пробіли, синтаксична помилка): новий
    # стан запрошення і межі рядків від рядка команди до нього.
    notRun @1 :NotRun;
    refused @2 :ShellRefusal;
  }
}

struct NotRun {
  prompt @0 :PromptState;
  from @1 :UInt64;
  to @2 :UInt64;
}

# Відповідь `hide` (PT-3.7) — на справжній мітці `B` після `cd`.
struct HideReply {
  union {
    done @0 :HideDone;
    refused @1 :ShellRefusal;
  }
}

struct HideDone {
  # `true` — bash у каталозі, що просили; `false` — `cd` не вдався, bash
  # лишився де був.
  entered @0 :Bool;
  prompt @1 :PromptState;
}

# Відповідь `request` (PT-3.8).
struct BridgeReply {
  union {
    reply @0 :Data;
    refused @1 :ShellRefusal;
  }
}

interface Shell {
  # Рядок з Prompt (SL-4.2): виконується, як набраний; `service` — службова
  # команда (SL-4.3): видно в прокрутці, в історію не йде. Стає в чергу мосту
  # (PT-3.5); відповідь — у кінці ходу. `key` — ключ запиту (PT-2.13):
  # повтор ключа рядка вдруге не виконує, а віддає відповідь першого.
  command @0 (line :Text, service :Bool, key :RequestKey) -> (reply :ShellCommandReply);
  # Прихований `cd` (SL-4.5) у каталог панелі `dir` (PT-3.24): без сліду в
  # прокрутці й історії. Стає в чергу в мить надходження, а каталог
  # розв'язує у свій хід, тож може йти конвеєром за `Panel.open`; шлях —
  # логічний (`Listing.path`). Відповідь — на справжній мітці `B` (PT-3.7),
  # подій `prompt` і `place` за цей хід нема.
  hide @1 (dir :Dir) -> (reply :HideReply);
  # Запит мосту (SL-4.4): `complete` (рядок, курсор у знаках, каталог) —
  # відповідь, як `Runner.complete`; `var` (ім'я) — значення; `expand`
  # (слово) — шлях; `parse` (рядок) — `+` чи `-`. Стає в чергу; кинутий
  # виклик скасовує доповнення.
  request @2 (kind :Text, args :List(Text)) -> (reply :BridgeReply);
  # Ввід — об'єкт-потік (PT-2.38). Поки Shell не бере вводу, ввід у pty не
  # йде, а стає набраним наперед (SL-3.8, PT-3.13). `eof` — Ctrl+D на
  # порожньому Prompt (SL-5.9): байт 0x04 у pty повз правило SL-3.8.
  input @3 () -> (input :Input);
  resize @4 (cols :UInt16, rows :UInt16) -> ();
  # Сигнал (PT-2.39); вільному Shell сигнальна клавіша — набране наперед.
  signal @5 (sig :Signal) -> ();
  # Полотно screen Shell; перший кадр — повний.
  attach @6 (sink :ScreenSink, palette :Palette) -> ();
  release @7 () -> ();
  # Логічні рядки емулятора за наскрізними номерами, як `Run.lines`.
  lines @8 (from :UInt64, count :UInt32) -> (lines :List(Data), first :UInt64, end :UInt64);
  # Закрити Shell (SL-12.5): вільний — одразу; зайнятий — лише з `force`,
  # інакше `busy` = true і нічого не робиться. Закриття — `SIGHUP` групі bash.
  close @9 (force :Bool) -> (busy :Bool);
}

# Чому Shell не стартував (PT-3.9).
struct ShellFailure {
  union {
    # Нема першої мітки `B` за 15 с: група bash отримала `SIGKILL`.
    noPrompt @0 :Void;
    # Bash вийшов до першого запрошення: код.
    exitedEarly @1 :Int32;
  }
}

interface ShellSink {
  # Нове запрошення після команди — з Prompt чи набраної людиною на screen
  # Shell (PT-3.3). Прихований `cd` цієї події не дає: його результат —
  # відповідь `hide`.
  prompt @0 (state :PromptState) -> ();
  # Команда `command` пішла: її номер, наскрізний логічний рядок, з якого
  # починається вивід, і текст команди — рядок мосту чи, для набраної на
  # screen Shell, рядок readline між запрошенням і міткою `C` (SL-6.5).
  started @1 (command :UInt64, line :UInt64, seq :UInt64, text :Text) -> ();
  # Команда `command` скінчилась: код і межі виводу — від `from` до `to`
  # (не включно).
  finished @2 (command :UInt64, code :Int32, from :UInt64, to :UInt64, seq :UInt64) -> ();
  # Набране, поки Shell не брав вводу (SL-3.8, PT-3.13): одна подія на
  # запрошення, текст у порядку набору; лишається в Opsbox, доки приймач не
  # відповів. `typed` — скільки останніх байтів набрано вже після кінця
  # команди (мітка `D`) чи вільному Shell: це клавіші наступної команди, а не
  # непрочитане програмою (SL-5.8a).
  typeahead @3 (bytes :Data, typed :UInt32) -> ();
  # Програма чекає вводу з термінала (SL-3.10): рядок курсора; секрет — без
  # відлуння.
  waiting @4 (question :Text, secret :Bool) -> ();
  answered @5 () -> ();
  # Програма взяла альтернативний екран чи відпустила.
  screen @6 (alt :Bool, seq :UInt64) -> ();
  # Заголовок програми (OSC 0/2); порожній — скинуто.
  title @7 (text :Text) -> ();
  # Bash вийшов після того, як стартував: Shell зникає зі списку сесії.
  exited @8 (code :Int32) -> ();
  # Попередження людині (bash до 5.1, DR-295): Pult показує раз.
  warning @9 (text :Text) -> ();
  # Місце Prompt змінилось без нового запрошення (перемальовування після
  # зміни розміру, Ctrl+L): рядок, стовпець, логічний рядок (PT-3.3).
  # `seq` у цих подіях — номер стану terminal, на якому Opsbox її обробив
  # (NF-2.4): Pult застосовує подію, коли полотно має кадр із номером, не
  # меншим; 0 — одразу.
  place @10 (row :UInt16, col :UInt16, line :UInt64, seq :UInt64) -> ();
  # Shell не стартував (PT-3.9, R-07): Shell зникає зі списку сесії.
  failed @11 (reason :ShellFailure) -> ();
}

# Стан Shell (SL-3.4).
enum ShellState { starting @0; free @1; busy @2; hidden @3; }

# Остання команда Shell (PT-3.4, PT-3.14): лишається до початку наступної.
struct LastCommand {
  # 0 — команд ще не було.
  number @0 :UInt64;
  # Рядок з Prompt; порожній — набрано на screen Shell.
  line @1 :Text;
  finished @2 :Bool;
  code @3 :Int32;
  from @4 :UInt64;
  to @5 :UInt64;
  # Ключ запиту `command` (PT-3.4); порожній — набрано на screen Shell.
  key @6 :RequestKey;
}

struct ShellInfo {
  id @0 :UInt64;
  # Каталог bash — логічний `$PWD` (PT-3.10).
  dir @1 :Data;
  state @2 :ShellState;
  last @3 :LastCommand;
  title @4 :Text;
  # Місце запрошення, як в останній події `prompt` (вільний Shell).
  row @5 :UInt16;
  col @6 :UInt16;
  line @7 :UInt64;
  # Програма чекає вводу (SL-3.10).
  waiting @8 :Bool;
  question @9 :Text;
  secret @10 :Bool;
  alt @11 :Bool;
  # Ключ запиту `open` (PT-2.13).
  key @12 :RequestKey;
}

# --- Полотно Run screen (SH-10) ---------------------------------------------

interface ScreenSink {
  # Повернення = Pult застосував кадр.
  frame @0 (frame :Frame) -> ();
}

enum CursorShape { block @0; underline @1; beam @2; hollow @3; hidden @4; }

struct Frame {
  cols @0 :UInt16;
  rows @1 :UInt16;
  # Усі рядки: перший кадр, після resize, після attach.
  full @2 :Bool;
  # Лише нові стилі.
  styles @3 :List(StyleDef);
  scrolls @4 :List(Scroll);
  lines @5 :List(LineUpdate);
  cursor @6 :Cursor;
  # Біти: 0 APP_CURSOR, 1 APP_KEYPAD, 2 MOUSE_CLICK, 3 MOUSE_DRAG, 4 MOUSE_MOTION,
  # 5 SGR_MOUSE, 6 UTF8_MOUSE, 7 BRACKETED_PASTE, 8 FOCUS_IN_OUT, 9 ALT_SCREEN,
  # 10 ALTERNATE_SCROLL.
  modes @7 :UInt32;
  title @8 :Text;
  bell @9 :Bool;
  # OSC 52 від програми — лише запис.
  clipboard @10 :Text;
  hasClipboard @11 :Bool;
  # Номер стану terminal, з якого зібрано кадр (NF-2.2). Кадр іде й без
  # видимих змін, коли номер виріс (NF-2.3).
  seq @12 :UInt64;
}

# Рядок: текст одним `Text` і відрізки `runs`: стиль:16, вид:2 (0 звичайний,
# 1 широкий, 2 комбінований), довжина в знаках:14.
struct LineUpdate {
  row @0 :UInt16;
  col @1 :UInt16;
  wrap @2 :Bool;
  text @3 :Text;
  runs @4 :List(UInt32);
  # Місце рядка в документі (виводі Run, як його нумерує `Run.lines`):
  # логічний рядок і знак, з якого починається цей рядок екрана. Номер
  # наскрізний (TM-3.6): з новим виводом не змінюється (DR-431).
  line @5 :UInt64;
  offset @6 :UInt32;
}

struct Scroll { top @0 :UInt16; bottom @1 :UInt16; count @2 :Int16; }

struct Cursor {
  row @0 :UInt16;
  col @1 :UInt16;
  shape @2 :CursorShape;
  visible @3 :Bool;
  blink @4 :Bool;
}

struct Color {
  union {
    default @0 :Void;
    named @1 :UInt8;
    indexed @2 :UInt8;
    rgb @3 :Rgb;
  }
}

struct StyleDef {
  id @0 :UInt16;
  fg @1 :Color;
  bg @2 :Color;
  underlineColor @3 :Color;
  # Біти: 0 bold, 1 dim, 2 italic, 3 inverse, 4 hidden, 5 strike, 6 underline,
  # 7 double, 8 curl, 9 dotted, 10 dashed.
  flags @4 :UInt16;
  # OSC 8.
  link @5 :Text;
}

# --- Запуски (P-8.3) ---------------------------------------------------------

# Приймач команди фільтрованого перегляду (bigjob entities EN-5): вивід
# росте у файлі на хості. Новий приймач (після обриву) отримує знімок —
# розмір і, якщо скінчилась, кінець.
interface FilterSink {
  # Файл виводу виріс до `size` байтів.
  grew @0 (size :UInt64) -> ();
  # Команда скінчилась: stderr — повідомленням «Error» (`mcview_show_error`)
  # і причина кінця (PT-6.10).
  finished @1 (stderr :Text, end :FilterEnd) -> ();
}

# Чому скінчилась команда фільтрованого перегляду (PT-6.10).
struct FilterEnd {
  union {
    # Вийшла сама, з кодом.
    exited @0 :Int32;
    # Її вбив сигнал (номер).
    signalled @1 :Int32;
    # Вивід не записався (диск повний): текст помилки; вивід неповний.
    outputFailed @2 :Text;
  }
}

# Позиція у файлі: рядок з 1 (0 — «невідомий»), колонка, зсув і закладки
# редактора (рядки з нуля).
struct FilePos {
  line @0 :Int64;
  column @1 :Int64;
  offset @2 :UInt64;
  bookmarks @3 :List(UInt32);
}

# Файлова операція сесії, що йде (S-3.2).
struct OperationState {
  id @0 :UInt64;
  # Вид операції (OP-8.3).
  kind @1 :OperationKind;
  # Підпис, який склав Pult, і план (bigjob entities EN-10.2).
  label @2 :Text;
  background @3 :Bool;
  suspended @4 :Bool;
  # Час старту, секунди Unix: швидкість і ETA підхопленої операції.
  startedAt @5 :Int64;
  # Скінчена: підсумок, доки вікно не забрало його `forget` (§0.4, п. 5).
  finished @6 :Bool;
  errors @7 :UInt32;
  aborted @8 :Bool;
  # Ключ запиту `copy` чи `delete` (PT-6.1): дзеркало без номера знаходить
  # за ним свою операцію.
  key @9 :RequestKey;
}

enum OperationKind {
  copy @0;
  move @1;
  delete @2;
}

# Сесія табору для списку сесій (S-2.1).
struct SessionInfo {
  id @0 :UInt64;
  # UUID валізи; порожній — сесія без валізи.
  valise @1 :Text;
  # Назва валізи, під якою її відкрив Pult (S-2.2).
  name @2 :Text;
  # Машина Pult, що відкрив сесію чи підхопив її востаннє.
  machine @3 :Text;
  # Сесію тримає вікно (SC-4.1).
  held @4 :Bool;
  # Це сесія того з'єднання, що питає.
  current @5 :Bool;
  # Відколи вікна нема (секунди Unix); 0 — вікно є.
  detachedAt @6 :Int64;
  # Скільки секунд лишилось до закриття за простоєм; -1 — не закриється
  # (вікно є чи щось працює).
  idleLeft @7 :Int64;
  # Runs сесії: усі й ті, що працюють і не від'єднані (SH-14.5).
  runs @8 :UInt32;
  busyRuns @9 :UInt32;
  operations @10 :UInt32;
  # Пункти списку сесії зі зміненим буфером.
  unsaved @11 :UInt32;
  # Пункти списку сесії (bigjob screen-cache EK-7.4).
  files @12 :UInt32;
  # Змінені буфери, що пропадуть із закриттям сесії (EK-7.5).
  lost @13 :UInt32;
}


struct AttachedDocument {
  document @0 :Document;
}

# Запущена команда фільтрованого перегляду: номер у сесії. Шляху виводу в
# протоколі нема (PT-12.28): вивід — `Filter.output`.
struct StartedFilter {
  id @0 :UInt64;
}

# --- Командний інтерфейс (P-6.7) --------------------------------------------

# Приймач команд у Pult: виклик `zmc-cmd` зі shell сесії — як клавіша.
interface CommandSink {
  # `number` — номер виклику, наступний у межах сесії; `lowest` — найменший
  # номер, що в Opsbox досі чекає відповіді (PT-7.1). Виклик без відповіді
  # Opsbox повторює новому приймачу того самого вікна з тим самим номером;
  # повтор номера Pult не виконує вдруге, а відповідає тим, що дала чи дасть
  # перша, і забуває номери, менші за `lowest` (PT-7.2, PT-7.3).
  call @0 (command :Text, args :List(Text), data :Data, hasData :Bool,
           number :UInt64, lowest :UInt64)
    -> (result :Result(CommandReply));
}

# --- Пошук файлів (P-6.5) ---------------------------------------------------

# Параметри пошуку (`mc_find::Query`).
struct FindQuery {
  start @0 :VfsPath;
  nameMask @1 :Text;
  shellPatterns @2 :Bool;
  nameCaseSensitive @3 :Bool;
  recursive @4 :Bool;
  followSymlinks @5 :Bool;
  skipHidden @6 :Bool;
  ignoreDirs @7 :List(Text);
  content @8 :Text;
  contentRegex @9 :Bool;
  contentCaseSensitive @10 :Bool;
  wholeWords @11 :Bool;
  firstHit @12 :Bool;
}

struct FindHit {
  dir @0 :VfsPath;
  # Ім'я — байтами, як на диску (PF-4.1).
  name @1 :Data;
  line @2 :UInt64;
  hasLine @3 :Bool;
  isDir @4 :Bool;
}

# Приймач пошуку в Pult (`mc_find::Found`).
interface FindSink {
  scanning @0 (path :VfsPath) -> ();
  batch @1 (hits :List(FindHit)) -> ();
  finished @2 (total :UInt64, ignored :UInt64) -> ();
  # Пошук не почався чи обірвався: текст — у рядок стану вікна.
  failed @3 (text :Text) -> ();
}

# --- Порівняння каталогів (OP-8.1) -----------------------------------------

# Пара однойменних файлів однакового розміру: ім'я в обох каталогах.
struct CompareItem {
  name @0 :Data;
  size @1 :UInt64;
}

# Приймач порівняння в Pult (`mc_fileops::Compared`).
interface CompareSink {
  # Хід — для вікна прогресу; `finished` у ньому не приходить.
  progress @0 (event :Progress) -> stream;
  # Кінець: імена пар з різним вмістом; `cancelled` — перервано, позначок нема.
  finished @1 (differ :List(Data), cancelled :Bool) -> ();
  # Порівняння не відбулось (хост `ops://` недосяжний): помилка з видом.
  failed @2 (error :Error) -> ();
}

# --- Сесія (SPEC §38 SC-9.1) -------------------------------------
# Сама сесія тримає лише своє; решту віддає capability за поняттями. Клієнт
# бере їх одразу після узяття сесії, конвеєром.

interface Session {
  # Що живе в сесії: список відкритих файлів і операції (P-5.8). Runs — у
  # `Runner.list`.
  state @0 () -> (entries :List(EntryInfo), operations :List(OperationState));
  # Точка повернення вікна (`leftoff.conf`, S-2.3): табір тримає останню й
  # віддає її Pult, що сесію підхоплює.
  setReturnPoint @1 (text :Data) -> ();
  # Pult сесії приймає команди (P-6.7); відповідь — сокет сесії
  # (`ZMC_SOCKET` її Runs). Поки Pult відключений, виклик одразу отримує
  # помилку.
  setCommandSink @2 (sink :CommandSink) -> (result :Result(Data));
  # Runner сесії (SPEC §37 SH-12.1): запуски команд, доповнення, пошук у
  # виводі. `sink` — події сесії, не прив'язані до Run. `logLimit` — скільки
  # байтів виводу Runs тримати (SH-4.8).
  # Береться конвеєром (SC-9.1), тож не `Result`: Runner, якого не
  # вдалось створити, — збій зв'язку (DR-219).
  runner @3 (sink :RunnerSink, logLimit :UInt64) -> (runner :Runner);

  files @4 () -> (files :Files);
  panel @5 () -> (panel :Panel);
  viewer @6 () -> (viewer :Viewer);
  documents @7 () -> (documents :Documents);
  operations @8 () -> (operations :Operations);
  launch @9 () -> (launch :Launch);
  vfs @10 () -> (vfs :Vfs);
  history @11 () -> (history :History);
  claude @12 () -> (claude :Claude);
  valise @13 () -> (valise :Valise);
  # Що тримає вікно після повернення у свою сесію (bigjob entities §0.4,
  # п. 6): пункти списку з екраном, номери фільтрів і копій. Opsbox
  # від'єднує репліки решти пунктів (пункти лишаються в списку) і закриває
  # решту фільтрів і копій, створених на попередніх з'єднаннях; свіже нового
  # з'єднання не чіпає.
  held @14 (entries :List(UInt64), filters :List(UInt64), copies :List(UInt64)) -> ();
  # Shells сесії (shell-layer SL-15.1): запуск, список, повернення до Shell.
  shells @15 () -> (shells :Shells);
  # Закрити свою сесію (PT-5.14): відповідь — коли потік сесії її справді
  # закрив. Повноваження — сама capability; сесія, якої з'єднання вже не
  # тримає (її підхопило інше вікно), — `gone`.
  close @16 () -> (result :SessionClose);
}

# Що вийшло з `Session.close` (PT-5.14).
struct SessionClose {
  union {
    # Потік сесії її закрив.
    closed @0 :Void;
    # Сесії вже нема чи її тримає інше з'єднання.
    gone @1 :Void;
  }
}

# Файлова система хоста (P-5.3): лише знайти й створити (bigjob
# opsbox-protocol PT-6.13). Знайдене чи створене — `Node`; він лежить поза
# `Result` і ніколи не порожній: не знайдено — об'єкт-відмова, кожен метод
# якого відповідає тією самою помилкою (PT-2.30).
interface Files {
  # Файл чи каталог; `follow` — вузол того, куди веде симлінк.
  node @0 (path :VfsPath, follow :Bool) -> (node :Node, result :Result(Meta));
  # `all` — з батьками, як `mkdir -p` (F7 на диску). Наявний каталог —
  # `alreadyExists` у `result` (MC, `cmd.c:776`), але вузол — його.
  createDir @1 (path :VfsPath, all :Bool) -> (node :Node, result :Result(Meta));
  symlink @2 (target :Data, link :VfsPath) -> (node :Node, result :Result(Meta));
  hardLink @3 (from :VfsPath, to :VfsPath) -> (node :Node, result :Result(Meta));
  # Спецфайл з тим самим типом і номером (`mknod`, VO-2.4).
  mknod @4 (path :VfsPath, mode :UInt32, rdev :UInt64) -> (node :Node, result :Result(Meta));
  # Запис файла потоком (SC-9.2, FL-2.2, PT-6.16): право писати
  # перевіряється тут, до передачі; ціль відкриває перший шматок, і далі
  # вона пишеться потоком, без проміжної копії; `end` — дописано (з
  # атрибутами), `abort` — кинуто. `mode` — Replace, Append чи Resume
  # (копіювання на `ops://`, P-14.4). `sync` — перед кінцем `fsync` (SPEC
  # §45.2). `sparse` — джерело розріджене: нульові блоки потоку стають
  # дірками в цілі (DR-204). `createMode` — права нової цілі, коли
  # `hasCreateMode` (R-28). Приймач і вузол записаного файла — поза
  # `Result`; вузол дістає тотожність, коли перший шматок відкрив ціль, і
  # виклики на ньому до того чекають.
  write @5 (path :VfsPath, mode :WriteMode, sync :Bool, sparse :Bool, createMode :UInt32, hasCreateMode :Bool) -> (sink :ByteSink, node :Node, result :Result(WriteStart));
  # Тимчасовий файл `name` з умістом `data` у своєму каталозі 0700 на хості
  # — копія вікна (bigjob entities EN-4; SPEC transitions TS-3.6).
  # `executable` — з правами 0700: команда користувача, привезена з машини
  # Pult (P-8.1). Копія — поза `Result` (PT-6.26): не створено —
  # об'єкт-відмова.
  tempFile @6 (name :Data, data :Data, executable :Bool) -> (copy :Copy, result :Result(TempCopyInfo));
  # Місце — у локальну копію вікна на хості Opsbox (насосом, у своєму
  # каталозі); `policy` — чи повертати змінене на кінці власника. Локальне
  # місце — сам файл (`temporary` = false).
  localCopy @7 (path :VfsPath, policy :CopyPolicy) -> (copy :Copy, result :Result(TempCopyInfo));
  # Копія вікна за номером — для черги звільнень після переприв'язки
  # (PT-5.13, PT-12.24); невідомий номер — об'єкт-відмова, `release` на
  # якому нічого не робить.
  getCopy @8 (id :UInt64) -> (copy :Copy);
}

# Копія вікна на хості (PT-6.26): об'єкт сесії з номером. Кидок capability
# її не відпускає (PT-2.33); відпускає `release` або власник, якому копію
# передано в `Runner.run` чи `Viewer.runFiltered`.
interface Copy {
  # Копію відпущено: геть, або `keep` — лишити людині (у ній її дані).
  # Копію, передану Run чи фільтру, і копію сесії відпускають їхні власники:
  # тут нічого не робиться.
  release @0 (keep :Bool) -> ();
}

# Знайдений чи створений файл або каталог хоста (PT-6.14): шлях і
# тотожність, узята в мить знаходження (пристрій і inode; на SFTP — `stat`
# на сервері; в архіві й документі — тотожність їхнього файла). Кожен
# виклик спершу звіряє, що шлях досі називає ту саму сутність, і, якщо ні,
# відмовляє видом `changed`, нічого не зробивши (PT-2.34). Зміна вмісту на
# місці — не `changed`. Об'єкт з'єднання: живе, поки клієнт тримає
# capability (PT-2.31).
interface Node {
  metadata @0 () -> (result :Result(Meta));
  readLink @1 () -> (result :Result(Data));
  # Байти від `offset` — потоком у приймач (P-5.3, P-6.2); `count` = 0 — до
  # кінця. Результат — скільки передано (SC-9.2).
  read @2 (offset :UInt64, count :UInt64, sink :ByteSink) -> (result :Result(Count));
  # Переписати цей файл потоком, як `Files.write` (PT-6.16); вузол у
  # відповіді — цей самий. `unchanged` — відмовити `changed`, якщо розмір
  # чи час зміни вже не ті, що вузол бачив у мить знаходження чи після
  # свого останнього запису (PT-12.19).
  rewrite @3 (mode :WriteMode, sync :Bool, sparse :Bool, unchanged :Bool) -> (sink :ByteSink, node :Node, result :Result(WriteStart));
  # Власник, права, часи одним викликом у порядку I-12.23 (PT-6.15); кожен
  # крок пробується й після невдалого попереднього. Помилка самого вузла
  # (`changed`, `notFound`) — відмова всього виклику до першого кроку.
  setAttributes @4 (attributes :Attributes) -> (result :Result(AttributesSet));
  # Користувачі й групи машини, де лежить вузол (для сервера — з сервера):
  # списки діалогу chown.
  ownerTables @5 () -> (result :Result(OwnerTables));
  # Чи можна писати вузол до запису (SPEC §45.2); вузол не той —
  # `unknown`.
  writable @6 () -> (answer :Writable);
  # Вільне й усе місце; не дізнатися — помилка.
  statfs @7 () -> (result :Result(Free));
  dirSize @8 () -> (result :Result(Count));
  canonicalize @9 () -> (result :Result(VfsPath));
  # Зняти дописаний шматок: повтор Append після збою (SPEC §45.2, R-01).
  # Ціль відкривається без обрізання; інший файл під тим самим ім'ям —
  # помилка.
  undoAppend @10 (anchor :Anchor) -> (result :Result(Void));
  # Файл, симлінк, спецфайл чи порожній каталог — за видом вузла.
  remove @11 () -> (result :Result(Void));
  # Той самий вузол на новому місці.
  rename @12 (to :VfsPath) -> (node :Node, result :Result(Meta));
  # Для каталогу; на вузлі, що не каталог, — `notADirectory`.
  child @13 (name :Data, follow :Bool) -> (node :Node, result :Result(Meta));
  createDir @14 (name :Data) -> (node :Node, result :Result(Meta));
  symlink @15 (name :Data, target :Data) -> (node :Node, result :Result(Meta));
  # Новий файл `name` у каталозі потоком, як `Files.write`.
  write @16 (name :Data, mode :WriteMode, sync :Bool, sparse :Bool, createMode :UInt32, hasCreateMode :Bool) -> (sink :ByteSink, node :Node, result :Result(WriteStart));
  # Режим Info (F-1.18, PT-6.19): дані файла й файлової системи під ним;
  # лише локальний вузол хоста, інакше — `unsupported`.
  info @17 () -> (result :Result(PathInfo));
  # Чи файл розріджений (`is_sparse` хоста): джерело з `ops://` знає свою
  # розрідженість, і ціль пише нулі дірками (EN-2.1, R-133).
  isSparse @18 () -> (result :Result(Sparse));
}

struct Sparse {
  sparse @0 :Bool;
}

# Чи можна писати місце (SPEC §45.2): певна відмова чи невідомо (вирішить
# відкриття цілі, SPEC transitions TS-9.2).
enum Writable { yes @0; no @1; unknown @2; }

# Чи повертати копію на місце (EN-4.1): `atEnd` — на кінці власника, якщо
# програма копію змінила.
enum CopyPolicy { never @0; atEnd @1; }

struct TempCopyInfo {
  id @0 :UInt64;
  path @1 :Data;
  # Копія тимчасова; `false` — це сам локальний файл, без прибирання.
  temporary @2 :Bool;
}

# Невдале повернення копії на місце (EN-4.4): копію лишено людині в `kept`.
struct CopyFailure {
  place @0 :VfsPath;
  error @1 :Error;
  kept @2 :Data;
}

struct OwnerTables {
  users @0 :List(IdName);
  groups @1 :List(IdName);
}

# Панель (P-6.1).
interface Panel {
  # Відкрити каталог панелі (PT-6.19): каталог — поза `Result`, не
  # відкрився — об'єкт-відмова з тією самою помилкою (PT-2.30).
  # `followLinks` — «Cd follows links» (логічний шлях замість справжнього).
  # Стеження за каталогом стає ще до читання і копить зміни, доки не прийде
  # `Dir.watch` (PT-6.20).
  open @0 (path :VfsPath, followLinks :Bool) -> (dir :Dir, result :Result(Listing));
  # Запис за повним шляхом (панелізація): `name` — як показувати.
  entry @1 (name :Data, path :VfsPath) -> (result :Result(DirEntry));
  # Панелізація (F-4.8): імена від `root` → корінь списку й записи (`lstat`
  # кожного); рядки `файл:рядок:…` — з позицією. Запис, якого нема, випадає;
  # будь-яка інша помилка запису — помилка всього виклику (PT-6.9). Імена —
  # байтами, як на диску (PF-4.2).
  panelize @2 (root :VfsPath, names :List(Data)) -> (result :Result(Panelized));
  # Перечитати записи панелізованого списку; зниклі випадають, решта помилок —
  # як у `panelize`.
  restat @3 (root :VfsPath, names :List(PanelName)) -> (result :Result(PanelItems));
}

# Відкритий каталог панелі (PT-6.19): вузол-каталог (`Node`, тотожність у
# мить відкриття) і ще перечитування й стеження. Шлях — логічний, яким
# панель показує каталог (`Listing.path`); його бере `Shell.hide`. Об'єкт
# з'єднання: кинутий — стеження знімається (PT-2.31).
interface Dir extends(Node) {
  # Перечитати той самий каталог; шлях називає вже інший — `changed`.
  list @0 () -> (result :Result(Listing));
  # Зміни каталогу — у `listener`: зміна — `changed` після тиші, каталог
  # видалено чи переміщено — `gone` (PT-6.8). Зміни від відкриття до цього
  # виклику не губляться: перша подія — `changed`. Каталог, за яким стежити
  # не можна (архів, сервер), мовчить.
  watch @1 (listener :DirListener) -> (watch :Watch);
}

# Переглядач (P-6.2).
interface Viewer {
  # Знайти файл для перегляду (bigjob opsbox-protocol PT-6.23): відкритий
  # файл — поза `Result`, не відкрився — об'єкт-відмова з тією самою
  # помилкою (PT-2.30). Відповідь — stat і перша сторінка; не звичайний файл
  # — помилка `unsupported` (`mcview_load`).
  open @0 (path :VfsPath) -> (file :ViewFile, result :Result(Probe));
  # Filtered view (F-8.15): `sh -c command` у каталозі `cwd`, вивід — у
  # файл на хості, про ріст — у `sink`. Команда живе в сесії (EN-5.2), а не
  # в з'єднанні; копії вікна `copies` переходять до неї, перевірені, як у
  # `Runner.run` (PT-2.35). Команда — об'єкт довгої дії `Filter` поза
  # `Result` (PT-2.10, PT-6.25): не запустилась — об'єкт-відмова; вивід
  # читається лише через `Filter.output` (PT-12.28).
  runFiltered @1 (command :Text, cwd :Data, sink :FilterSink, copies :List(Copy)) -> (filter :Filter, result :Result(StartedFilter));
  # Команда `id` — новому приймачеві (після обриву): знаходження з об'єктом
  # поза `Result`; невідомий номер — об'єкт-відмова `notFound`.
  attachFilter @2 (id :UInt64, sink :FilterSink) -> (filter :Filter, result :Result(Void));
  # Команда за номером без приймача — для черги звільнень після
  # переприв'язки (PT-5.13, PT-12.24); невідомий номер — об'єкт-відмова,
  # `forget` на якому нічого не робить.
  getFilter @3 (id :UInt64) -> (filter :Filter);
}

# Команда фільтрованого перегляду (PT-6.25, R-136): об'єкт сесії з номером.
# Кидок capability її не зупиняє (PT-2.33); зупиняє `forget`.
interface Filter {
  # Переглядач закрито: команда зупиняється, файл виводу й копії — геть.
  # Повтор і забута команда — нічого (PT-2.15).
  forget @0 () -> ();
  # Вивід як відкритий файл переглядача, що росте на місці (PT-6.23):
  # файл — поза `Result`, не відкрився чи команди вже нема — об'єкт-відмова.
  output @1 () -> (file :ViewFile, result :Result(Probe));
}

# Файл, відкритий для перегляду (PT-6.23, PT-12.18): тримає файл відкритим
# (для `sftp://` — на сервері, для архіву — вікно в архіві, для `ops://` —
# `ViewFile` хоста) і індекс рядків: уже пораховані початки рядків
# лишаються, і `lineOf` та `lineOffset` рахують від найближчого відомого.
# Кожен виклик спершу звіряє тотожність (PT-2.34): файл, підмінений іншим, —
# `changed`; файл, що виріс на місці, — той самий. Об'єкт з'єднання: живе,
# поки клієнт тримає capability (PT-2.31); незалежні виклики на ньому не
# впорядковані (PT-2.3), і жоден не міняє того, що бачать інші.
interface ViewFile {
  # Байти від `offset` — потоком у приймач; `count` = 0 — до кінця.
  # Результат — скільки передано.
  read @0 (offset :UInt64, count :UInt64, sink :ByteSink) -> (result :Result(Count));
  # Зсув початку рядка `line` (з одиниці): далекий перехід рахує Opsbox.
  lineOffset @1 (line :UInt64) -> (result :Result(Count));
  # Номер рядка (з нуля), у якому лежить `offset`.
  lineOf @2 (offset :UInt64) -> (result :Result(Count));
  # Пошук у файлі (`mcview_do_search`): вперед — перший збіг із початком у
  # `[from, to)`, назад — останній у `[0, from]`. Кинутий запит зупиняє пошук.
  # Шукає по рядках без `\r` (SPEC instant-open FO-3.4), декодуючи сторінкою
  # `codepage` (порожня — UTF-8).
  search @3 (pattern :Text, options :SearchOptions, from :UInt64, to :UInt64, codepage :Text) -> (result :Result(Found));
  # Поточний stat і перша сторінка: файл, що виріс, — з новим розміром.
  probe @4 () -> (result :Result(Probe));
  # Рядків у файлі, як у Zed: переносів (`\n`, `\r\n`, самотній `\r`)
  # плюс один (FO-11.1).
  lines @5 () -> (result :Result(Count));
  # Перше читання вікна навколо `pos` однією відповіддю (FO-11.5): `start`
  # — початок рядка чи межа шматка довгого рядка, байти — до `pos + after`,
  # відсунутого на межу знака.
  window @6 (pos :UInt64, after :UInt32) -> (result :Result(FileWindow));
  # Частини документа Markdown навколо місця (SPEC markdown-render MR-4.4):
  # та, де місце, і сусідні, поки не набереться `before` байтів перед ним і
  # `after` після. `known` — версія тексту, яку Pult уже має, 0 — ніякої.
  markdown @7 (at :MarkdownAt, before :UInt32, after :UInt32, known :UInt64) -> (result :Result(MarkdownParts));
}

# Місце в документі Markdown.
struct MarkdownAt {
  union {
    # Рядок з нуля; за кінцем — останній.
    line @0 :UInt64;
    # Байт файла.
    offset @1 :UInt64;
    # Заголовок за slug, як у GitHub.
    heading @2 :Text;
    # Текст виноски за міткою.
    footnote @3 :Text;
  }
}

struct MarkdownParts {
  # Не рендериться: текст не в UTF-8 чи частина завелика. Решти полів нема.
  plain @0 :Bool;
  # Такого заголовка чи виноски нема; частин теж.
  absent @1 :Bool;
  # Хеш тексту: той самий текст — та сама версія, звідки б він не був.
  version @2 :UInt64;
  size @3 :UInt64;
  lines @4 :UInt64;
  # Рядок місця, з нуля.
  line @5 :UInt64;
  # Перший рядок і перший байт першої частини.
  firstLine @6 :UInt64;
  offset @7 :UInt64;
  # Частини підряд, без проміжків.
  text @8 :List(Text);
  # Рядки `[мітка]: адреса` всього документа; порожнє, коли версія — `known`.
  definitions @9 :Text;
}

# Перше читання вікна файла (FO-2.4, FO-11.5).
struct FileWindow {
  start @0 :UInt64;
  end @1 :UInt64;
  # Байти `[start, end)`.
  data @2 :Data;
  # `start` посеред рядка — на межі шматка (FO-2.2).
  cut @3 :Bool;
  # Сторінка вікна посеред рядка (FO-2.3): UTF-8 чи запасна сторінка Pult.
  # Вікно з початку рядка сторінку вирішує в Pult.
  utf8 @4 :Bool;
  # Довжина рядка перед `start` — знаки й байти файла (FO-3.2; байти —
  # стовпець запитів lscode з першого етапу F4, SPEC lscode LC-5.1).
  chars @5 :UInt64;
  bytes @6 :UInt64;
}

# Список відкритих файлів сесії й документи редактора (P-6.3, bigjob
# screen-cache EK-2.1). Пункт — файл у списку, об'єкт `Entry` (PT-5.8); буфер
# — документ, спільний для пунктів усіх сесій табору. Тут лишаються
# знаходження й списки (PT-2.28).
interface Documents {
  # Пункт для файла `place`: наявний (лише `how` оновлюється) чи новий;
  # безіменне місце — завжди новий (EK-1.3). Об'єкт пункту — одразу, тож
  # `open` чи `view` на ньому йдуть конвеєром (PT-5.9, PT-5.10).
  add @0 (place :DocPlace, how :EntryHow) -> (entry :Entry, number :UInt64, existed :Bool);
  # Репліка пункту `number` — новому приймачу (P-5.8); правки, яких копія
  # Pult (`version`) ще не бачила, — у відповіді. Знаходження (PT-2.30):
  # пункт — поза `Result`; пункту чи репліки нема — об'єкт-відмова і
  # `notFound`.
  attach @1 (number :UInt64, version :List(Stamp), listener :DocumentListener)
    -> (entry :Entry, result :Result(AttachedDocument));
  # Список сесії, у порядку номерів. Pult питає, коли список потрібен.
  list @2 () -> (entries :List(EntryInfo));
  # Пункти, незбережене яких пропаде, якщо закрити цю сесію (EK-4.3):
  # буфер змінений, а всі його пункти — у цьому списку.
  closing @3 () -> (entries :List(EntryInfo));
  # Пункт за номером без репліки — для черги звільнень після переприв'язки
  # (PT-5.13); невідомий номер — об'єкт-відмова, `close`, `setHow` і
  # `savePos` на якому нічого не роблять (PT-2.15).
  entry @4 (number :UInt64) -> (entry :Entry);
}

# Пункт списку відкритих файлів сесії (PT-5.8, R-135): об'єкт сесії з
# номером. Кидок capability його не закриває (PT-2.33); закриває `close`.
# Закритий пункт на `setHow`, `savePos` і `close` нічого не робить.
interface Entry {
  # Буфер пункту для нової репліки: знайдений за місцем чи щойно прочитаний;
  # текст (без правок) — потоком у `text`, решта — у відповіді, разом із
  # розміром файла й позицією з `filepos`. `fallback` — сторінка для файла
  # не в UTF-8. Файла ще нема — порожній документ. `sizeLimit` — поріг
  # «File is too large» (PT-5.9): файл більший — відмова `tooLarge` з
  # розміром, документ не відкрито; 0 — без межі.
  open @0 (fallback :Text, sizeLimit :UInt64, listener :DocumentListener, text :ByteSink)
    -> (result :Result(DocumentState));
  # Файл пункту для перегляду (PT-5.10, PT-6.23): відкритий файл — поза
  # `Result`, не відкрився — об'єкт-відмова; у відповіді — початок файла й
  # позиція з `filepos`.
  view @1 () -> (file :ViewFile, result :Result(Viewed));
  # Інший показ пункту (F3 після F4 на тому самому файлі).
  setHow @2 (how :EntryHow) -> ();
  # Позиція у файлі без закриття (PT-5.11): екран лишається відкритим.
  # Безіменний пункт позиції не має — нічого.
  savePos @3 (pos :FilePos) -> ();
  # Закрити пункт: лічильник буфера меншає, на нулі буфер закривається з
  # викиданням незбереженого (EK-1.5); позиція `pos` (якщо `hasPos`) —
  # у `filepos`. `discard` Opsbox не читає: закриття на нулі завжди
  # викидає незбережене й прибирає чернетку (DJ-1.2, DJ-1.10); поле лишено
  # заради сумісності схеми.
  close @4 (discard :Bool, pos :FilePos, hasPos :Bool) -> ();
}

# Довгі файлові операції (P-6.5).
interface Operations {
  # Копіювання чи переміщення `sources` у каталог `target`.
  # `label` — підпис операції (його складає Pult), `background` — план: на
  # екрані чи у фоні (bigjob entities EN-10.2). `id` — номер у сесії.
  # `key` — ключ запиту (PT-6.1): повтор віддає ту саму операцію новому
  # приймачу, як `attach`.
  copy @0 (sources :List(VfsPath), target :VfsPath, mode :CopyMode, sourceMask :Text,
           targetMask :Text, options :CopyOptions, sink :OperationSink, label :Text, background :Bool,
           key :RequestKey)
    -> (operation :Operation, id :UInt64);
  # Видалення з питанням про непорожній каталог; `trash` — у кошик хоста за
  # freedesktop Trash, без питання (B-213, DR-521).
  delete @1 (targets :List(VfsPath), sink :OperationSink, label :Text, background :Bool, key :RequestKey,
             trash :Bool)
    -> (operation :Operation, id :UInt64);
  # Пошук файлів: знахідки — у `sink`; кнопки вікна — `operation`.
  find @2 (query :FindQuery, sink :FindSink) -> (operation :Operation);
  # Операція `id` сесії — новому приймачу (S-3.2): хід — з поточного стану,
  # питання, що чекає, — знову. Знаходження (PT-2.30): `operation` — поза
  # `Result` і не порожня; невідомий номер — об'єкт-відмова і `notFound` у
  # `result`.
  attach @3 (id :UInt64, sink :OperationSink) -> (operation :Operation, result :Result(Void));
  # Вміст однойменних файлів каталогів `left` і `right` (Compare directories,
  # Thorough): які з пар `items` різні — у `sink`; кнопки вікна — `operation`.
  compare @4 (left :VfsPath, right :VfsPath, items :List(CompareItem), sink :CompareSink)
    -> (operation :Operation);
}

# Запуски поза Runner (P-8.3): те, що не є запуском для людини (SH-1.3).
interface Launch {
  # Програма з аргументами в каталозі `cwd`, stdin — порожній (SC-9.3):
  # `captureStdout` — stdout у відповідь (external panelize — `sh -c`), інакше
  # він порожній; stderr — у відповідь завжди.
  # Середовище — Opsbox, без змінних вікна (RE-1.3, RE-4.2).
  run @0 (program :Data, args :List(Data), cwd :Data, captureStdout :Bool)
    -> (result :Result(Captured));
  # Тип файла для правил `mc.ext.ini` (`file`, `describe_file`).
  describeFile @1 (path :Data) -> (result :Result(Text));
}

# VFS хоста: сервери й архіви (P-8.4, B-045).
interface Vfs {
  # Підключитися до сервера з хоста Opsbox; питання `ssh` — через `asker`.
  # `ops` — підключення `ops://` (SPEC розділ 14), а не SFTP.
  connect @0 (server :Server, ops :Bool, asker :Asker) -> (result :Result(Void));
  # Active VFS: архіви в кеші індексів і підключені сервери SFTP — шляхами
  # VFS у синтаксисі MC.
  active @1 () -> (paths :List(Data));
  # «Free VFSs now» (PT-6.22): звільнити підключення й індекси архівів,
  # яких не тримає жоден живий об'єкт будь-якої сесії (`Dir`, `Node`,
  # `ViewFile`, пункт списку з місцем на них).
  free @2 () -> ();
}

# Історія файлів (P-7.2). Ключ — шлях VFS (для файла з сервера — адреса
# `sftp://`). Позиції у файлах читає й пише пункт списку (`Entry`, PT-5.11).
interface History {
  # Історія переглянутих і редагованих файлів — від старих до свіжих.
  files @0 () -> (result :Result(Paths));
  # Записи історії файлів — геть (B-015): Delete і Shift+Delete у списку.
  forget @1 (paths :List(Data)) -> (result :Result(Void));
}

struct Paths {
  paths @0 :List(Data);
}

# Claude Code на хості (doc/SPEC-zmc.md §31).
interface Claude {
  # Логін з машини Pult (A-6.2, CS-4.5): кладеться в
  # `<конфіг>/.credentials.json` хоста, якщо там логіну нема.
  login @0 (credentials :Data) -> (result :Result(Void));
  # Де `claude` на хості (CS-4.4); порожній — нема.
  available @1 () -> (result :Result(Data));
  # Живі сесії Claude Code на хості (реєстр `<конфіг>/sessions/`, CS-8.2):
  # для показу; дії над chat перевіряють це самі (PT-6.28).
  live @2 () -> (result :Result(ClaudeLiveList));
  # Chats каталогу `dir`, у назві чи транскрипті яких є `text`, без
  # урахування регістру (CS-5.5): їхні сесії.
  search @3 (dir :Data, text :Text) -> (result :Result(ClaudeSessions));
  # Chats директорії `from` — до `to` скриптом `claude-move` (CS-7.1, CS-7.2):
  # його вивід, рядок на chat; пропущене — теж там.
  move @4 (from :Data, to :Data) -> (result :Result(Text));
  # Chats Claude Code каталогу `dir`, від свіжих, кожен зі своїм об'єктом
  # `Chat` (PT-6.28).
  chats @5 (dir :Data) -> (result :Result(ClaudeChats));
  # Скільки непорожніх chats має `dir` разом із підкаталогами — за `cwd`
  # транскрипту в усіх каталогах chats, тим самим правилом, що й `move`
  # (CS-7.1 п. 1, CS-7.3): число для питання про перенос.
  under @6 (dir :Data) -> (result :Result(ClaudeCount));
}

struct ClaudeCount {
  count @0 :UInt32;
  # Пам'ять проєкту (`memory/`) у каталозі chats директорії: переїжджає й
  # тоді, коли транскриптів уже нема (R-113).
  memory @1 :Bool;
}

struct ClaudeLiveList {
  live @0 :List(ClaudeLive);
}

# Валіза в таборі (P-10.4, P-11.1, doc/SPEC-zmc.md §30.17).
interface Valise {
  # Розпакувати валізу `valise` (UUID) у сесії: `bashHistory` — історія bash
  # валізи; робоча копія табору (VL-5.2): нема — ця історія, є — злиття: ця,
  # далі робоча копія. Відповідь — те, що стало робочою копією: Pult пише
  # це у валізу. `shellrc` — файл ініціалізації Parent shell (`hasShellrc` —
  # чи він є). `listener` — куди слати зміни валізи від інших сесій. Після
  # повторного підключення — знову, з новим приймачем. `name` — назва валізи
  # для списку сесій (S-2.2). Знаходження (PT-5.15, PT-2.30): `unpacked` —
  # розпакована валіза, поза `Result` і не порожня; не розпакувалась —
  # об'єкт-відмова з тією самою помилкою.
  unpack @0 (valise :Text, bashHistory :Data, shellrc :Data, hasShellrc :Bool, listener :ValiseListener, name :Text)
    -> (unpacked :Unpacked, result :Result(Data));
}

# Валіза, розпакована в сесії (PT-5.15): дії над нею — без UUID. Об'єкт
# з'єднання: кидок нічого не робить, валіза лишається розпакованою до кінця
# сесії.
interface Unpacked {
  # Сесія змінила файл валізи (`hotlist`, `menu`, `history`): табір передає
  # новий уміст решті сесій цієї валізи.
  changed @0 (file :Text, content :Data) -> ();
  # Робоча копія історії bash цієї валізи в таборі — для злиття з валізою при
  # закритті сесії (doc/SPEC-zmc.md §30.17 V-5.3); `present` — вона є.
  packBashHistory @1 () -> (result :Result(PackedHistory));
}

struct PackedHistory {
  content @0 :Data;
  present @1 :Bool;
}

# --- Усередині Opsbox: потік документів ------------------------------------
# Сесії живуть кожна у своєму потоці, а буфер файла один на табір (P-11.2):
# документи — в окремому потоці, і потік сесії говорить із ним цим
# інтерфейсом через пару сокетів у процесі. Об'єкт — один на сесію.
interface DocsHub {
  # Як `Documents.add`; `drafts` — ключ чернеток сесії (UUID валізи чи
  # `none`) для буфера, що пункт прочитає вперше. Пункт — той самий об'єкт,
  # що потік сесії віддає Pult (PT-5.13).
  add @0 (place :DocPlace, how :EntryHow, drafts :Text) -> (entry :Entry, number :UInt64, existed :Bool);
  # Як `Documents.attach`.
  attach @1 (number :UInt64, version :List(Stamp), listener :DocumentListener, drafts :Text)
    -> (entry :Entry, result :Result(AttachedDocument));
  # Як `Documents.list` (і для `Session.state`).
  list @2 () -> (entries :List(EntryInfo));
  # Як `Documents.closing`.
  closing @3 () -> (entries :List(EntryInfo));
  # Як `Session.held` для пунктів.
  held @4 (entries :List(UInt64)) -> ();
  # Сесія закривається (EK-4.4): усі пункти списку закриваються.
  release @5 () -> ();
  # Як `Documents.entry`.
  entry @6 (number :UInt64, drafts :Text) -> (entry :Entry);
}

# Приймач валізи в Pult (P-11.1, P-12.3).
interface ValiseListener {
  # Інша сесія змінила файл валізи: показати новий уміст, у валізу не писати.
  changed @0 (file :Text, content :Data) -> ();
}

# --- Узяти сесію (SPEC §38.3) -----------------------------

# Як з'єднання бере сесію.
struct Take {
  union {
    # Нова сесія.
    new @0 :Void;
    # Своя сесія після обриву (P-5.8).
    resume @1 :UInt64;
    # Сесія з дерева сесій табору (S-5).
    pickup @2 :TakePickup;
  }
}

struct TakePickup {
  id @0 :UInt64;
  # Відібрати в іншого вікна.
  take @1 :Bool;
}

# Як сесію взято; `restored` — повернення свого вікна до сесії, яку
# Opsbox підняв з диска після перезапуску (bigjob screen-cache EK-5.6):
# процесів сесії вже нема.
enum TakeKind { opened @0; resumed @1; pickedUp @2; restored @3; }

# Чому сесію закрив цей процес Opsbox (PT-5.4): простій (EK-5.8),
# `closeSession` з'єднання, що сесії не тримало (F8 у списку сесій), Close
# свого вікна.
enum SessionEnd { idle @0; closedFromList @1; closedByWindow @2; }

# Що вийшло з `closeSession` (PT-5.5).
struct SessionClosed {
  union {
    # Потік сесії її закрив.
    closed @0 :Void;
    # Сесії вже нема (повтор закриття — не помилка).
    gone @1 :Void;
    # Сесію тримає вікно; текст — його машина (TS-10.2).
    held @2 :Text;
  }
}

# Чому сесію не взято.
struct Refusal {
  union {
    # Взято.
    none @0 :Void;
    # Сесію тримає інше вікно; текст — його машина.
    busy @1 :Text;
    # Сесію відібрало інше вікно (S-5.3).
    taken @2 :Void;
    # Сесії вже нема: її закрив цей процес Opsbox, з причиною (PT-5.4).
    ended @3 :SessionEnd;
    # Номера сесії процес не знає: Opsbox перезапускався (P-4.8).
    noSession @4 :Void;
    # Рукостискання не було чи збірка інша (DR-201).
    version @5 :Void;
    # Сесію не відкрито: помилка з видом (OP-8.10).
    failed @6 :Error;
  }
}

interface Opsbox {
  # Рукостискання (P-5.5, DR-201): відбиток збірки обох боків (`mc_proto::BUILD`)
  # і хост Opsbox. `machine` — хост машини Pult (список сесій, S-2.2). Номер
  # методу й поле `build` @0 в обидва боки не міняються ніколи: за ними бік
  # бачить іншу збірку. Решта схеми між збірками нічим не обмежена.
  hello @0 (build :Text, machine :Text) -> (build :Text, host :HostInfo);
  # Узяти сесію (SC-3.2). `window` — номер вікна Pult (S-5.3).
  # Відмова — `refusal`, тоді `session` порожня.
  # `returnPoint` — точка повернення підхопленої сесії (S-2.3).
  takeSession @1 (how :Take, window :UInt64)
    -> (session :Session, id :UInt64, kind :TakeKind, returnPoint :Data, refusal :Refusal);
  # Ідентифікатори валіз, розпакованих у сесіях табору (P-13.2: таку валізу
  # не видалити й не перейменувати).
  unpacked @2 () -> (valises :List(Text));
  # Сесії табору (S-2.1).
  sessions @3 () -> (sessions :List(SessionInfo));
  # Закрити сесію `id`, якої з'єднання не тримає (SC-4.5, PT-5.14): F8 у
  # списку сесій і своя сесія під час «Reconnecting». Покинуту — закрито;
  # сесію, яку тримає вікно (і те, що кличе, — свою тримає `Session.close`),
  # — ні. Відповідь — коли потік сесії справді її закрив чи вирішив не
  # закривати (PT-5.5): ту, що тримає вікно, чи чужу, яку Opsbox ще не визнав
  # покинутою (канал віддаленого табору ще живий), — `held` (SPEC transitions
  # TS-10.2).
  closeSession @4 (id :UInt64) -> (result :SessionClosed);
}
