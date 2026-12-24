# zmc-shell.bash — Shell в Opsbox (SPEC shell-layer SL-3, SL-4): мітки OSC 133,
# міст до живого bash, набране наперед, прихована команда. Підключається з
# rcfile Shell (`mc_subshell::shell_rcfile`) після файлів людини, тож вони
# його не перекривають (SL-3.2).
#
# Вхід — змінні, які ставить rcfile:
#   __zmc_dir           — службовий каталог Shell:
#       request    — запит Opsbox: поля, кожне закінчене NUL; перше — номер
#                    запиту, друге — вид, далі аргументи;
#       reply      — FIFO відповіді: записи (PT-2.24) — номер запиту, вид,
#                    довжина вмісту в байтах, вміст, NUL; запис не довший за
#                    PIPE_BUF, тож ядро не перемішує записів кількох процесів;
#       answer.N   — відповідь на запит N, задовга для запису у FIFO (`file`);
#       taken      — рядки історії bash, виконані з Prompt (SL-3.6): Opsbox
#                    забирає їх на мітці B і чистить файл;
#       typeahead  — набране, але не прочитане програмою (SL-3.9), так само;
#   __zmc_complete_bash — шлях `zmc-complete.bash`: доповнення й повноту рядка
#                    рахує підоболонка, що його підключає, тож у самому shell
#                    його обгорток compgen і type немає.

__zmc_request=$__zmc_dir/request
__zmc_reply=$__zmc_dir/reply
__zmc_taken=$__zmc_dir/taken
__zmc_typeahead=$__zmc_dir/typeahead
__zmc_hist_seen=
__zmc_hist_n=
__zmc_hist_c=
__zmc_ran=
__zmc_hide_rows=
__zmc_hide_bottom=
__zmc_hide_status=0
__zmc_nonce=
__zmc_served=
__zmc_prompt_n=0
declare -a __zmc_req=()

# Поля запиту Opsbox: номер — у `__zmc_nonce`, решта — у масив `__zmc_req`.
__zmc_read_request() {
    local __zmc_f
    __zmc_req=()
    while IFS= read -r -d '' __zmc_f; do __zmc_req+=("$__zmc_f"); done < "$__zmc_request"
    __zmc_nonce=${__zmc_req[0]}
    __zmc_req=("${__zmc_req[@]:1}")
}

# Запис у FIFO (PT-2.24, PT-2.25): номер, вид, довжина, вміст — одним
# вбудованим `printf`, тож пастка сигналу не розриває його навпіл.
__zmc_put() {
    printf '%s\0%s\0%s\0%s\0' "$1" "$2" "$3" "$4" > "$__zmc_reply"
}

# Довжина $1 у байтах — у `__zmc_size` (локаль C лише тут).
__zmc_byte_len() {
    local LC_ALL=C
    __zmc_size=${#1}
}

# Запис відповіді $3 виду $2 на запит $1: довший за PIPE_BUF — у файл
# `answer.$1` і записом `file` з його розміром.
__zmc_record() {
    local __zmc_size
    __zmc_byte_len "$3"
    if ((${#1} + ${#2} + ${#__zmc_size} + __zmc_size + 4 > 4096)); then
        printf '%s' "$3" > "$__zmc_dir/answer.$1"
        __zmc_put "$1" file "$__zmc_size" ''
    else
        __zmc_put "$1" "$2" "$__zmc_size" "$3"
    fi
}

# Відповідь Opsbox на поточний запит.
__zmc_answer() {
    __zmc_record "$__zmc_nonce" reply "$1"
}

# Перший елемент PROMPT_COMMAND (SL-3.3, SL-3.4): мітка D з кодом виходу,
# набране наперед і рядок історії — у файли, логічний каталог — OSC 7
# (PT-3.10, `%` — `%25`), мітка A. Код виходу бере першою дією і першою ж
# повертає: решта PROMPT_COMMAND бачить той самий `$?`.
__zmc_pre() {
    local __zmc_status=$?
    if [[ -n ${__zmc_hist_opts-} ]]; then
        eval "$__zmc_hist_opts"
        __zmc_hist_opts=
    fi
    if [[ -n $__zmc_hide_rows ]]; then
        # Прихована команда (SL-4.5): старе запрошення — геть, `$?` — той, що
        # був. Запрошення внизу screen (PT-3.12): `__zmc_hide` поставив
        # область прокрутки без нижнього рядка, тож перевід рядка
        # `accept-line` курсора не зрушив і екрана не прокрутив — його не
        # рахувати.
        __zmc_status=$__zmc_hide_status
        if [[ -n $__zmc_hide_bottom ]]; then
            printf '\e7\e[r\e8'
            ((--__zmc_hide_rows > 0)) && printf '\e[%dA' "$__zmc_hide_rows"
            printf '\r\e[J'
        else
            printf '\e[%dA\r\e[J' "$__zmc_hide_rows"
        fi
        __zmc_hide_rows= __zmc_hide_bottom=
    else
        printf '\e]133;D;%s;zmc=%s\a' "$__zmc_status" "$__zmc_mark"
        __zmc_line_end
    fi
    __zmc_take_typeahead
    __zmc_take_history
    printf '\e]7;file://%s%s\a' "${HOSTNAME-}" "${PWD//%/%25}"
    printf '\e]133;A;zmc=%s\a' "$__zmc_mark"
    return "$__zmc_status"
}

# Вивід без кінцевого переводу рядка (B-159): запрошення — з нового рядка,
# як PROMPT_SP zsh і fish, без позначки. Рядок завширшки з термінал: зі
# стовпця 0 він лишає курсор у тому самому рядку (відкладений перенос), і `\r`
# повертає на початок; з будь-якого іншого стовпця він переходить на новий
# рядок, а вивід лишається над ним. Інакше readline, перемальовуючи рядок
# команди з Prompt (`__zmc_take`), затер би вивід разом зі старим запрошенням.
__zmc_line_end() {
    local __zmc_cols=${COLUMNS:-0}
    ((__zmc_cols > 0)) || return 0
    printf '%*s\r\e[K' "$__zmc_cols" ''
}

# Черга вводу термінала — у файл (SL-3.9): readline ще не читає, а те, що
# людина набрала під час команди і чого та не прочитала, у черзі вже є.
# Режим термінала повертається точно такий, як був: readline зберігає його
# собі.
__zmc_take_typeahead() {
    local __zmc_tty __zmc_buf= __zmc_c
    __zmc_tty=$(stty -g 2>/dev/null) || return 0
    stty -icanon -echo min 0 time 0 2>/dev/null
    while read -t 0; do
        IFS= read -r -N 1 -t 1 __zmc_c || break
        __zmc_buf+=$__zmc_c
    done
    stty "$__zmc_tty" 2>/dev/null
    [[ -n $__zmc_buf ]] && printf '%s' "$__zmc_buf" >> "$__zmc_typeahead"
    return 0
}

# Останній запис історії — номер у `__zmc_n`, текст у `__zmc_c`.
__zmc_last_history() {
    local __zmc_e
    __zmc_n= __zmc_c=
    __zmc_e=$(HISTTIMEFORMAT= builtin history 1)
    [[ $__zmc_e =~ ^[[:space:]]*([0-9]+)\*?[[:space:]]+(.*)$ ]] && __zmc_n=${BASH_REMATCH[1]} __zmc_c=${BASH_REMATCH[2]}
}

# Рядок, який bash виконав з Prompt, — у файл (SL-3.6): між запрошеннями
# щось виконувалось (позначка з `PS0`, `__zmc_ran`), і останній запис історії
# інший — номером чи текстом, — ніж запам'ятований наприкінці попереднього
# циклу, отже його щойно виконано; він уже з розширенням історії і за
# `HISTCONTROL` людини. Ознака — пара «номер, текст», а не ріст `HISTCMD`: з
# `erasedups` повтор стирає старий запис, і номер не росте (R-24, як
# `__zmc_sub_hist` вкладеного bash). Без позначки (прихований `cd`, порожній
# рядок) нічого не береться: запис, який перенумерувала чи дописала спільна
# історія людини (`history -c; history -r`, `history -n`), не новий.
# Службова команда (SL-4.3) в історію не потрапляє взагалі (`__zmc_take`).
__zmc_take_history() {
    local __zmc_n __zmc_c
    if [[ -n $__zmc_ran ]]; then
        __zmc_last_history
        if [[ -n $__zmc_hist_seen && -n $__zmc_n ]] && { [[ $__zmc_n != "$__zmc_hist_n" ]] || [[ $__zmc_c != "$__zmc_hist_c" ]]; }; then
            printf '%s\n' "$__zmc_c" >> "$__zmc_taken"
        fi
    fi
    __zmc_ran=
}

# Останній запис історії — у `__zmc_hist_*` (SL-3.6): наприкінці циклу
# запрошення, після `PROMPT_COMMAND` людини, тож її спільна історія в наступне
# порівняння вже не потрапляє.
__zmc_seen_history() {
    local __zmc_n __zmc_c
    __zmc_last_history
    __zmc_hist_seen=1 __zmc_hist_n=$__zmc_n __zmc_hist_c=$__zmc_c
}

# Останній елемент PROMPT_COMMAND (SL-3.3): `__zmc_pre` — знову перший, якщо
# присвоєння рядка його зсунуло (bash ≥ 5.1 міняє лише елемент 0); мітки A і
# B — у PS1, навіть якщо його щоразу наново складає PROMPT_COMMAND людини.
# Свої мітки прибираються всі, а не лише крайні: префікс перед старим PS1
# (`venv/bin/activate`, `conda activate`) лишає стару мітку A всередині.
# Мітка B несе номер запрошення: bash рахує його, розкриваючи PS1, тож
# кожне заново надруковане запрошення — після команди, після рядка, якого
# bash не виконав, без `PROMPT_COMMAND` — має новий номер, а
# перемальовування рядка readline (після `bind -x`, Ctrl+L, зміна розміру)
# показує той самий.
# Тут же — останній запис історії для наступного порівняння, а в `PS0` —
# мітка C і позначка «команда була» (SL-3.6), навіть якщо людина `PS0`
# переписала (R-135); позначка не падає й з `set -u`.
__zmc_post() {
    if [[ ${PROMPT_COMMAND@a} == *a* && ${PROMPT_COMMAND[0]} != __zmc_pre ]]; then
        PROMPT_COMMAND=(__zmc_pre "${PROMPT_COMMAND[@]}")
    fi
    __zmc_seen_history
    # Мітки тримаються на розкритті `PS1` і `PS0` (номер запрошення,
    # позначка «команда була»): `promptvars` — на кожному запрошенні, хоч би
    # людина його вимкнула (SPEC prompt-commitment PC-8, R-130, R-279).
    shopt -s promptvars
    local __zmc_c=$'\e]133;C;zmc='"$__zmc_mark"$'\a'
    [[ $PS0 == *"$__zmc_c"* ]] || PS0+=$__zmc_c
    [[ $PS0 == *__zmc_ran=1* ]] || PS0+='${__zmc_ps0[__zmc_ran=1]-}'
    # Свої мітки — з ключем цього Shell (R-10): мітки програм у терміналі
    # Opsbox відрізняє за ним.
    local __zmc_a=$'\\[\e]133;A;zmc='"$__zmc_mark"$'\a\\]' __zmc_b=$'\\[\e]133;B;zmc='"$__zmc_mark"';n=$((__zmc_prompt_n+=1))'$'\a\\]'
    PS1=${PS1//"$__zmc_a"/}
    PS1=${PS1//"$__zmc_b"/}
    PS1=$__zmc_a$PS1$__zmc_b
}

# Міст (SL-4.2): команда з Prompt — у рядок readline; виконує її `accept-line`
# макросу, тож вона стає в прокрутку й історію, як набрана.
__zmc_take() {
    __zmc_read_request
    # Рядок з Prompt іде в історію й тоді, коли bash нічого не виконав
    # (синтаксична помилка, `PS0` нема): позначку ставить сам міст (R-161).
    __zmc_ran=1
    # Рядок з мосту bash виконує одразу: `histverify` і `histreedit`
    # повернули б його в readline без виконання й без мітки (SL-4.2,
    # R-28). Свої налаштування людини — назад у `__zmc_pre`.
    __zmc_hist_opts=$(shopt -p histverify histreedit)
    shopt -u histverify histreedit
    # Службова команда (SL-4.3) в історію не йде: `HISTIGNORE` на один рядок
    # не дає bash і записати її, і стерти з `erasedups` старший такий самий
    # запис людини (R-140).
    if [[ ${__zmc_req[0]} == service ]]; then
        if [[ -v HISTIGNORE ]]; then
            __zmc_hist_opts+="; HISTIGNORE=${HISTIGNORE@Q}"
        else
            __zmc_hist_opts+='; unset HISTIGNORE'
        fi
        HISTIGNORE='*'
    fi
    READLINE_LINE=${__zmc_req[1]}
    READLINE_POINT=${#READLINE_LINE}
}

# Запит Opsbox (SL-4.4): відповідь — у FIFO, у термінал і в історію —
# нічого. Послідовність Opsbox повторює, поки нема першого запису відповіді
# (PT-3.15), тож той самий запит може прийти вдруге: обслужений номер —
# у `__zmc_served`, і повтор нічого не робить — ні другого фонового
# розрахунку, ні другого запису.
__zmc_serve() {
    __zmc_read_request
    [[ $__zmc_nonce == "$__zmc_served" ]] && return
    __zmc_served=$__zmc_nonce
    local __zmc_n
    case ${__zmc_req[0]} in
        complete) __zmc_serve_complete "${__zmc_req[1]}" "${__zmc_req[2]}" "${__zmc_req[3]}" ;;
        var)
            __zmc_n=${__zmc_req[1]}
            if [[ $__zmc_n =~ ^[A-Za-z_][A-Za-z0-9_]*$ && -v $__zmc_n ]]; then __zmc_answer "+${!__zmc_n}"; else __zmc_answer -; fi
            ;;
        expand)
            __zmc_expand "${__zmc_req[1]}"
            __zmc_answer "$__zmc_word"
            ;;
        parse)
            if ( . "$__zmc_complete_bash"; __zmc_line_complete "${__zmc_req[1]}" ) 2>/dev/null; then __zmc_answer +; else __zmc_answer -; fi
            ;;
        *) __zmc_answer '' ;;
    esac
}

# Перші $2 байтів рядка $1 — у `__zmc_head` (локаль C лише тут).
__zmc_head_bytes() {
    local LC_ALL=C
    __zmc_head=${1:0:$2}
}

# Доповнення (SL-4.4): ліниве завантаження специфікації — у самому shell, щоб
# довантажене лишилось; розрахунок — у фоновому завданні з
# `zmc-complete.bash`, номер якого — перший запис відповіді (`pid`):
# скасування вбиває його разом із дітьми. На цьому записі хід запиту
# кінчається (PT-3.5): bash уже в readline, а результат завдання пише сам.
__zmc_serve_complete() {
    local __zmc_head __zmc_cmd __zmc_out=$__zmc_dir/answer.$__zmc_nonce
    __zmc_head_bytes "$1" "$2"
    read -r __zmc_cmd _ <<<"$__zmc_head"
    if [[ -n $__zmc_cmd ]] && ! complete -p -- "$__zmc_cmd" &>/dev/null; then
        if declare -F _comp_load &>/dev/null; then
            _comp_load -- "$__zmc_cmd" &>/dev/null
        elif declare -F __load_completion &>/dev/null; then
            __load_completion "$__zmc_cmd" &>/dev/null
        fi
    fi
    # Розрахунок — у фоновому завданні, тож readline не блокується й міст
    # відповідає на інші запити, поки доповнення рахується (SL-4.4).
    # Моніторинг на час запуску вимкнено; `[1] pid` інтерактивний bash друкує
    # у свій stderr і без нього — тому запуск у дужках із stderr геть. `disown`
    # прибирає завдання, щоб не було `Done`. Скасування (SH-7.4) — SIGTERM
    # завданню, його trap пише запис `killed`.
    local __zmc_mon=; [[ $- == *m* ]] && __zmc_mon=1
    set +m
    { __zmc_complete_bg "$__zmc_nonce" "$1" "$2" "$3" "$__zmc_out" </dev/null &>/dev/null & } 2>/dev/null
    local __zmc_bg=$!
    disown "$__zmc_bg" 2>/dev/null
    [[ -n $__zmc_mon ]] && set -m
    __zmc_record "$__zmc_nonce" pid "$__zmc_bg"
}

# Фонове доповнення (PT-3.15): результат — у свій файл `answer.N` і записом
# `file` з розміром файла (файл прибирає Opsbox); SIGTERM — записом `killed`.
__zmc_complete_bg() {
    local __zmc_size
    trap "__zmc_put $1 killed 0 ''; exit" TERM
    . "$__zmc_complete_bash"
    __zmc_tmpdir=$__zmc_dir
    __zmc_complete "$2" "$3" "$4" 9 > "$5"
    [[ -s $5 ]] || printf '{"candidates":[],"options":{},"error":"empty"}' > "$5"
    __zmc_size=$(command wc -c < "$5")
    __zmc_put "$1" file "${__zmc_size//[!0-9]/}" ''
}

# Розкриття аргументу `cd` (SL-4.4): `~`, `~user` і `$VAR` — без підстановки
# команд і шаблонів. Результат — у `__zmc_word`.
__zmc_expand() {
    local __zmc_w=$1 __zmc_t __zmc_i=0
    if [[ $__zmc_w =~ ^(~[A-Za-z0-9_.-]*)(/.*)?$ ]]; then
        eval "__zmc_t=${BASH_REMATCH[1]}"
        __zmc_w=$__zmc_t${BASH_REMATCH[2]}
    fi
    while ((__zmc_i++ < 32)) && [[ $__zmc_w =~ \$(\{([A-Za-z_][A-Za-z0-9_]*)\}|([A-Za-z_][A-Za-z0-9_]*)) ]]; do
        __zmc_t=${BASH_REMATCH[2]}${BASH_REMATCH[3]}
        __zmc_w=${__zmc_w/"${BASH_REMATCH[0]}"/${!__zmc_t}}
    done
    __zmc_word=$__zmc_w
}

# Прихована команда (SL-4.5): каталог — bash, число рядків старого запрошення
# — `__zmc_pre`, що його зітре; `$?` лишається той, що був. Запрошення в
# нижньому рядку screen (третє поле — рядків screen, PT-3.12): область
# прокрутки без нижнього рядка, тож перевід рядка `accept-line` у ньому не
# прокручує екрана; `__zmc_pre` її знімає.
__zmc_hide() {
    __zmc_hide_status=$?
    __zmc_read_request
    builtin cd -- "${__zmc_req[1]}" 2>/dev/null
    __zmc_hide_rows=${__zmc_req[2]:-1}
    if ((${__zmc_req[3]:-0} > 1)); then
        __zmc_hide_bottom=1
        printf '\e7\e[1;%dr\e8' "$((__zmc_req[3] - 1))"
    fi
}

# Послідовності мосту (SL-4.1, SL-4.2) — у трьох keymap readline: людина з
# `set editing-mode vi` після Esc стоїть у `vi-command`.
__zmc_bind() {
    local __zmc_m
    for __zmc_m in emacs vi-insert vi-command; do
        bind -m "$__zmc_m" -x '"\e[9872~": __zmc_take'
        bind -m "$__zmc_m" '"\e[9873~": accept-line'
        bind -m "$__zmc_m" '"\e[9871~": "\e[9872~\e[9873~"'
        bind -m "$__zmc_m" -x '"\e[9874~": __zmc_serve'
        bind -m "$__zmc_m" -x '"\e[9876~": __zmc_hide'
        bind -m "$__zmc_m" '"\e[9875~": "\e[9876~\e[9873~"'
    done
}
__zmc_bind
unset -f __zmc_bind

# Мітки (SL-3.3): `__zmc_pre` першим, `__zmc_post` останнім; у bash до 5.1
# PROMPT_COMMAND — рядок лише з наших функцій. `C` у PS0 ставить `__zmc_post`
# ще до першого запрошення.
if ((BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1))); then
    if [[ ${PROMPT_COMMAND@a} == *a* ]]; then
        PROMPT_COMMAND=(__zmc_pre "${PROMPT_COMMAND[@]}" __zmc_post)
    elif [[ -n ${PROMPT_COMMAND-} ]]; then
        PROMPT_COMMAND=(__zmc_pre "$PROMPT_COMMAND" __zmc_post)
    else
        PROMPT_COMMAND=(__zmc_pre __zmc_post)
    fi
else
    # Bash до 5.1 (DR-295): PROMPT_COMMAND людини не підтримується — рядкова
    # склейка ламається на `history -a;` і подібному. Мітки є; про старий
    # bash Opsbox попереджає раз (doc/COMPATIBILITY.md).
    PROMPT_COMMAND="__zmc_pre; __zmc_post"
fi
