# zmc-complete.bash — доповнення bash як дані, без термінала й без readline.
#
# Підключається (source) у bash, де вже завантажено bash-completion (і, за бажанням,
# ~/.bashrc). Дає дві функції:
#
#   __zmc_complete LINE POINT DIR [TYPE]
#       Доповнити рядок LINE з курсором на байті POINT у каталозі DIR.
#       TYPE — COMP_TYPE: 9 (Tab), 63 (подвійний Tab, «?»; за замовчуванням),
#       33 «!», 37 «%», 64 «@», 42 «*» (як у readline).
#       Друкує JSON одним рядком:
#         {"line","point","word","word_start","candidates":[...],"options":{...},
#          "spec":"complete ...","cmd":..,"ms":..,"error":null|"..."}
#       word        — слово readline, яке заміняється (від word_start до курсора),
#       word_start  — байт, з якого вставляти кандидата;
#       candidates  — COMPREPLY разом із запасними джерелами (-o default, dirnames,
#                     plusdirs, bashdefault, -X, -P, -S), без сортування readline;
#       options     — підсумкові параметри: статичні з `complete -p` плюс зміни
#                     `compopt` усередині функції доповнення.
#
# Цикл запитів Parent shell — `zmc-parent.bash`. Драйвер перенесено з
# argy/research/bash-completion/a/bcomp.bash (REPORT-bash-completion.md, SPEC-shell SH-7).
# Тимчасові файли — у `$__zmc_tmpdir` (каталог Runner сесії).

# Межі команд у рядку (bash: COMMAND_SEPARATORS у bashline.c).
__zmc_cmdseps=';|&(){}`'$'\n'

# compopt поза справжнім доповненням падає («not currently executing completion
# function»). Підміняємо: без імен команд — записуємо зміни в __zmc_copts,
# з іменами чи -D/-E/-I — передаємо вбудованій.
declare -gA __zmc_copts=()
compopt() {
    local a i=0 mode= opt names=0 print=1
    local -a args=("$@")
    for ((i = 0; i < ${#args[@]}; i++)); do
        a=${args[i]}
        case $a in
            -o | +o) print=0; i=$((i + 1)) ;;
            -D | -E | -I) names=1 ;;
            --) names=$(( ${#args[@]} - i - 1 > 0 )); break ;;
            -*) ;;
            *) names=1 ;;
        esac
    done
    if ((names)); then
        builtin compopt "$@"
        return
    fi
    if ((print)); then
        local o out=
        for o in "${!__zmc_copts[@]}"; do
            [[ ${__zmc_copts[$o]} == 1 ]] && out+=" -o $o" || out+=" +o $o"
        done
        printf 'compopt%s\n' "$out"
        return 0
    fi
    for ((i = 0; i < ${#args[@]}; i++)); do
        case ${args[i]} in
            -o) __zmc_copts[${args[i + 1]}]=1; i=$((i + 1)) ;;
            +o) __zmc_copts[${args[i + 1]}]=0; i=$((i + 1)) ;;
        esac
    done
    return 0
}

# Зняти лапки й \ зі слова так, як це робить readline перед доповненням імен
# файлів (bash_dequote_filename): \x → x, '…' → …, "…" → … (у "…" \ лише перед $`"\).
__zmc_dequote() {
    local s=$1 out= i c q= n=${#1}
    for ((i = 0; i < n; i++)); do
        c=${s:i:1}
        if [[ $q == "'" ]]; then
            [[ $c == "'" ]] && q= || out+=$c
        elif [[ $q == '"' ]]; then
            if [[ $c == '"' ]]; then q=
            elif [[ $c == \\ && ${s:i+1:1} == [\$\`\"\\] ]]; then out+=${s:i+1:1}; ((i++))
            else out+=$c; fi
        elif [[ $c == \\ ]]; then
            out+=${s:i+1:1}; ((i++))
        elif [[ $c == [\'\"] ]]; then
            q=$c
        else
            out+=$c
        fi
    done
    REPLY=$out
}

# compgen поза справжнім доповненням поводиться інакше, ніж у ньому (bash 5.2,
# pcomplete.c: pcomp_filename_completion_function і readline
# rl_filename_completion_function):
#   * у справжньому доповненні слово для compgen -f знімається від лапок двічі:
#     раз — евристикою bash для bash-completion (слово ≠ $2 і містить лапки чи \),
#     раз — readline, якщо в рядку до курсора були лапки чи \ (rl_completion_found_quote);
#     поза доповненням у `bash -c` — жодного разу: readline не ініціалізований, і
#     rl_filename_dequoting_function не встановлена;
#   * $NAME у каталозі розкриває bash_directory_completion_hook, якого поза readline нема.
# Під час __zmc_complete (__zmc_active) для дій над файлами робимо це самі: знімаємо
# лапки потрібну кількість разів, розкриваємо $NAME / ${NAME} на початку і
# повертаємо префікс $NAME назад, як його показує readline.
compgen() {
    if [[ -z ${__zmc_active-} || $# -lt 2 || ${*: -2:1} != -- ]]; then
        builtin compgen "$@"
        return
    fi
    local w=${*: -1} a files=0
    for a in "${@:1:$#-1}"; do
        case $a in -[a-zA-Z]*[fd]* | -f | -d | file | directory) files=1 ;; esac
    done
    if ((files == 0)) || [[ $w != *[\\\'\"\$]* ]]; then
        builtin compgen "$@"
        return
    fi
    local REPLY=$w n=0
    [[ $w != "$__zmc_text" && $w == *[\\\'\"]* ]] && ((n++))
    ((__zmc_fq)) && ((n++))
    while ((n-- > 0)); do __zmc_dequote "$REPLY"; done
    local dq=$REPLY pre= exp=
    if [[ $dq =~ ^\$(\{([A-Za-z_][A-Za-z0-9_]*)\}|([A-Za-z_][A-Za-z0-9_]*))/ ]]; then
        local name=${BASH_REMATCH[2]}${BASH_REMATCH[3]}
        pre=${BASH_REMATCH[0]}
        exp=${!name-}/
        dq=$exp${dq:${#pre}}
    fi
    local -a out
    local IFS=$'\n'
    out=($(builtin compgen "${@:1:$#-1}" "$dq"))
    unset IFS
    local m
    for m in "${out[@]}"; do
        [[ -n $pre && $m == "$exp"* ]] && m=$pre${m:${#exp}}
        printf '%s\n' "$m"
    done
    ((${#out[@]}))
}

# Скрипти доповнення перевіряють, чи compopt вбудована (Cobra: `[[ $(type -t compopt)
# == builtin ]]`, і від цього залежать і `complete -o nospace` при завантаженні, і
# виклики compopt +o default). Наші compopt і compgen — функції; для `type -t` вони
# мають лишатися вбудованими.
type() {
    if [[ $# == 2 && $1 == -t && ($2 == compopt || $2 == compgen) ]]; then
        echo builtin
        return 0
    fi
    builtin type "$@"
}

# Рядок → JSON-рядок у лапках.
__zmc_json() {
    local s=$1
    s=${s//\\/\\\\}
    s=${s//\"/\\\"}
    s=${s//$'\n'/\\n}
    s=${s//$'\t'/\\t}
    s=${s//$'\r'/\\r}
    s=${s//$'\e'/\\u001b}
    REPLY+="\"$s\""
}

# Кінець конструкції, що починається на позиції $2: '…', "…", (…) / {…} після $, `…`.
# Виставляє __zmc_end на позицію після неї (або на довжину рядка, якщо не закрита).
# Аналог skip_single_quoted / skip_double_quoted / extract_command_subst у bash.
__zmc_skip() {
    local s=$1 i=$2 n=${#1} c depth close open
    c=${s:i:1}
    case $c in
        \')
            for ((i = i + 1; i < n; i++)); do [[ ${s:i:1} == \' ]] && break; done
            ;;
        \")
            for ((i = i + 1; i < n; i++)); do
                c=${s:i:1}
                if [[ $c == \\ ]]; then
                    ((i++))
                elif [[ $c == '"' ]]; then
                    break
                elif [[ $c == '`' || ($c == '$' && ${s:i+1:1} == [\({]) ]]; then
                    [[ $c == '$' ]] && ((i++))
                    __zmc_skip "$s" "$i"
                    i=$((__zmc_end - 1))
                fi
            done
            ;;
        \`)
            for ((i = i + 1; i < n; i++)); do
                c=${s:i:1}
                if [[ $c == \\ ]]; then ((i++)); elif [[ $c == \` ]]; then break; fi
            done
            ;;
        \( | \{)
            open=$c
            [[ $c == '(' ]] && close=')' || close='}'
            depth=1
            for ((i = i + 1; i < n; i++)); do
                c=${s:i:1}
                if [[ $c == \\ ]]; then
                    ((i++))
                elif [[ $c == [\'\"\`] ]]; then
                    __zmc_skip "$s" "$i"
                    i=$((__zmc_end - 1))
                elif [[ $c == "$open" ]]; then
                    ((depth++))
                elif [[ $c == "$close" ]]; then
                    ((--depth == 0)) && break
                fi
            done
            ;;
        *)
            __zmc_end=$((i + 1))
            return
            ;;
    esac
    __zmc_end=$((i < n ? i + 1 : n))
}

# Чи на позиції i рядка s починається конструкція, яку __zmc_skip проходить цілою.
# («$(» і «${» — з доларом; сама конструкція починається з дужки.)
__zmc_opens() {
    local c=${1:$2:1}
    [[ $c == [\'\"\`] ]] && return 0
    [[ $c == '$' && ${1:$2+1:1} == [\({] ]]
}

# Чи символ на позиції $2 рядка $1 екранований або в лапках (bash: char_is_quoted).
# Як у bash, лапка, що відкриває закритий далі рядок, — теж «у лапках» (цикл до e
# включно), тож `a'b c'd` — одне слово для readline.
__zmc_quoted_at() {
    local s=$1 e=$2 i=0 __zmc_end
    while ((i <= e)); do
        if [[ ${s:i:1} == \\ ]]; then
            ((i++))
            ((i >= e)) && return 0
            ((i++))
            continue
        elif __zmc_opens "$s" "$i"; then
            [[ ${s:i:1} == '$' ]] && ((i++))
            __zmc_skip "$s" "$i"
            i=$__zmc_end
            ((i > e)) && return 0
            continue
        fi
        ((i++))
    done
    return 1
}

# Слово readline під курсором (_rl_find_completion_word): відкрита лапка — слово
# починається після неї; інакше — назад до символу з COMP_WORDBREAKS не в лапках.
# Виставляє __zmc_ws (початок, у символах) і __zmc_qc (відкрита лапка чи порожньо).
__zmc_rl_word() {
    local s=$1 p=$2 i c q= qs=-1 wb=${COMP_WORDBREAKS-$' \t\n"\'><=;|&(:'}
    for ((i = 0; i < p; i++)); do
        c=${s:i:1}
        if [[ $q == "'" ]]; then
            [[ $c == "'" ]] && q=
        elif [[ $c == \\ ]]; then
            ((i++))
        elif [[ -n $q ]]; then
            [[ $c == "$q" ]] && q=
        elif [[ $c == [\'\"] ]]; then
            q=$c qs=$i
        fi
    done
    __zmc_qc=$q
    if [[ -n $q ]]; then
        __zmc_ws=$((qs + 1))
        return
    fi
    for ((i = p - 1; i >= 0; i--)); do
        c=${s:i:1}
        if [[ $wb == *"$c"* ]] && ! __zmc_quoted_at "$s" "$i"; then
            break
        fi
    done
    __zmc_ws=$((i + 1))
}

# Межі поточної команди (find_cmd_start/find_cmd_end): виставляє __zmc_cs, __zmc_ce.
__zmc_cmd_bounds() {
    local s=$1 p=$2 i=0 c n=${#1} __zmc_end
    __zmc_cs=0 __zmc_ce=$n
    while ((i < n)); do
        c=${s:i:1}
        if [[ $c == \\ ]]; then
            ((i += 2))
            continue
        elif __zmc_opens "$s" "$i"; then
            [[ $c == '$' ]] && ((i++))
            __zmc_skip "$s" "$i"
            i=$__zmc_end
            continue
        elif [[ $__zmc_cmdseps == *"$c"* ]]; then
            if ((i < p)); then
                __zmc_cs=$((i + 1))
            else
                __zmc_ce=$i
                break
            fi
        fi
        ((i++))
    done
}

# Розбиття команди на COMP_WORDS (split_at_delims з SD_NOQUOTEDELIM|SD_COMPLETE):
# пробіли ділять слова, послідовність непробільних символів з COMP_WORDBREAKS —
# окреме слово; лапки, \, $(…), ${…}, `…` не ділять. Виставляє __zmc_words, __zmc_cword.
__zmc_split() {
    local s=$1 p=$2 n=${#1} i=0 j c d wb=${COMP_WORDBREAKS-$' \t\n"\'><=;|&(:'} __zmc_end
    d=${wb//[$' \t\n\'"']/}
    __zmc_words=() __zmc_cword=-1
    while :; do
        while ((i < n)) && [[ ${s:i:1} == [$' \t\n'] ]]; do ((i++)); done
        if ((__zmc_cword < 0 && p < i)) || ((i >= n)); then
            # Курсор у пробілах між словами чи в кінці після пробілу — порожнє слово.
            if ((__zmc_cword < 0)); then
                __zmc_cword=${#__zmc_words[@]}
                __zmc_words+=("")
            fi
            ((i >= n)) && break
        fi
        j=$i
        if [[ -n $d && $d == *"${s:i:1}"* ]]; then
            while ((j < n)) && [[ $d == *"${s:j:1}"* ]]; do ((j++)); done
        else
            while ((j < n)); do
                c=${s:j:1}
                if [[ $c == \\ ]]; then
                    ((j += 2))
                    continue
                elif __zmc_opens "$s" "$j"; then
                    [[ $c == '$' ]] && ((j++))
                    __zmc_skip "$s" "$j"
                    j=$__zmc_end
                    continue
                elif [[ $c == [$' \t\n'] || (-n $d && $d == *"$c"*) ]]; then
                    break
                fi
                ((j++))
            done
            ((j > n)) && j=$n
        fi
        if ((__zmc_cword < 0 && p >= i && p <= j)); then
            __zmc_cword=${#__zmc_words[@]}
        fi
        __zmc_words+=("${s:i:j-i}")
        i=$j
    done
}

# Розібрати рядок `complete -p` у змінні __zmc_spec_*.
__zmc_parse_spec() {
    __zmc_spec_F= __zmc_spec_C= __zmc_spec_G= __zmc_spec_W= __zmc_spec_X= __zmc_spec_P= __zmc_spec_S=
    __zmc_spec_actions=() __zmc_spec_opts=()
    local a
    shift # complete
    while (($#)); do
        a=$1
        shift
        case $a in
            -o) __zmc_spec_opts+=("$1"); shift ;;
            -A) __zmc_spec_actions+=(-A "$1"); shift ;;
            -F) __zmc_spec_F=$1; shift ;;
            -C) __zmc_spec_C=$1; shift ;;
            -G) __zmc_spec_G=$1; shift ;;
            -W) __zmc_spec_W=$1; shift ;;
            -X) __zmc_spec_X=$1; shift ;;
            -P) __zmc_spec_P=$1; shift ;;
            -S) __zmc_spec_S=$1; shift ;;
            -D | -E | -I | --) break ;;
            -[abcdefgjksuv]*) __zmc_spec_actions+=("$a") ;;
            *) break ;;
        esac
    done
}

# Рядок `complete -p АРГУМЕНТИ` у __zmc_spec без підоболонки $( ): через файл.
# Кожна $( ) — fork bash із завантаженим bash-completion, ~0,5–1 мс.
__zmc_cp() {
    builtin complete -p "$@" >"$__zmc_tmp.spec" 2>/dev/null || return 1
    IFS= read -r __zmc_spec <"$__zmc_tmp.spec"
}

# Перші $2 байтів рядка $1 у __zmc_pre (локаль C лише всередині функції).
__zmc_bytes() {
    local LC_ALL=C
    __zmc_pre=${1:0:$2}
}

# Довжина рядка $1 у байтах у __zmc_len.
__zmc_blen() {
    local LC_ALL=C
    __zmc_len=${#1}
}

# Специфікація для команди: точне ім'я, потім базове ім'я шляху, потім -D.
# Друкує рядок `complete ...` у __zmc_spec, повертає 1, якщо нема нічого.
__zmc_find_spec() {
    local cmd=$1
    __zmc_cp -- "$cmd" && return 0
    if [[ $cmd == */* ]]; then
        __zmc_cp -- "${cmd##*/}" && return 0
    fi
    __zmc_cp -D && return 0
    return 1
}

# Стандартні доповнення bash (bash_default_completion, без імен файлів).
__zmc_bash_default() {
    local text=$1
    case $text in
        \$\{*) COMPREPLY+=($(compgen -P '${' -S '}' -v -- "${text#??}")) ;;
        \$*) COMPREPLY+=($(compgen -P '$' -v -- "${text#?}")) ;;
        \~*/*) ;;
        # Імена користувачів readline показує як каталоги (~root/): filenames.
        \~*) COMPREPLY+=($(compgen -P '~' -u -- "${text#?}")) && opts[filenames]=1 ;;
        @*) shopt -q hostcomplete && COMPREPLY+=($(compgen -P '@' -A hostname -- "${text#?}")) ;;
    esac
}

# Доповнення імен файлів readline (rl_filename_completion_function) для тексту
# з прибраними \ .
__zmc_files() {
    local IFS=$'\n' t=$1
    [[ -z $__zmc_qc ]] && t=${t//\\/}
    COMPREPLY+=($(compgen ${2:--f} -- "$t"))
}

__zmc_complete() {
    local line=$1 bpoint=$2 dir=$3 ctype=${4:-63}
    local t0=$EPOCHREALTIME err= pre point REPLY printed= errout=
    local __zmc_tmp=${__zmc_tmpdir:-/dev/shm}/bcomp.$BASHPID
    # Позиція в байтах → у символах (COMP_POINT і індекси рядків bash — у символах).
    local __zmc_pre __zmc_len
    __zmc_bytes "$line" "$bpoint"
    pre=$__zmc_pre
    point=${#pre}
    local __zmc_cs __zmc_ce __zmc_ws __zmc_qc __zmc_cword __zmc_spec
    local -a __zmc_words
    local __zmc_spec_F __zmc_spec_C __zmc_spec_G __zmc_spec_W __zmc_spec_X __zmc_spec_P __zmc_spec_S
    local -a __zmc_spec_actions __zmc_spec_opts
    __zmc_copts=()
    local __zmc_active=1
    local OLDPWD_SAVE=$OLDPWD PWD_SAVE=$PWD
    builtin cd -- "$dir" 2>/dev/null || err="cd: $dir"

    __zmc_cmd_bounds "$line" "$point"
    local s=$__zmc_cs e=$__zmc_ce
    # Пропустити пробіли й присвоєння NAME=… перед командою (bash робить так само).
    local rest=${line:s:e-s} lead
    while :; do
        lead=${rest%%[![:space:]]*}
        rest=${rest:${#lead}}
        s=$((s + ${#lead}))
        if [[ $rest =~ ^[A-Za-z_][A-Za-z0-9_]*(\[[^]]*\])?\+?=[^[:space:]]*[[:space:]] ]] &&
            ((s + ${#BASH_REMATCH} <= point)); then
            s=$((s + ${#BASH_REMATCH}))
            rest=${rest:${#BASH_REMATCH}}
        else
            break
        fi
    done
    ((s > point)) && s=$point
    local cline=${line:s:e-s} cpoint=$((point - s))

    __zmc_rl_word "$line" "$point"
    local text=${line:__zmc_ws:point-__zmc_ws}
    # rl_completion_found_quote: у рядку до курсора є лапки чи \.
    local __zmc_text=$text __zmc_fq=0
    [[ ${line:0:point} == *[\\\'\"]* ]] && __zmc_fq=1
    __zmc_split "$cline" "$cpoint"

    COMP_LINE=$cline COMP_POINT=$cpoint COMP_CWORD=$__zmc_cword COMP_TYPE=$ctype COMP_KEY=9
    COMP_WORDS=("${__zmc_words[@]}")
    # Функції-обгортки (_command_offset) переписують COMP_WORDS — зберегти для звіту.
    local -a words0=("${COMP_WORDS[@]}")
    local cword0=$COMP_CWORD
    local cmd=${COMP_WORDS[0]} prev=
    ((COMP_CWORD > 0)) && prev=${COMP_WORDS[COMP_CWORD - 1]}
    COMPREPLY=()
    local used=
    local -A opts=()

    if ((COMP_CWORD == 0)); then
        # Перше слово (bashline.c, attempt_shell_completion): порожнє — специфікація
        # -E, а якщо її нема — -D (bash-completion на це заводить `complete -F
        # _minimal _EmptycmD_`, тож порожній рядок не доповнюється взагалі);
        # непорожнє — -I (bash 5+), якщо є, інакше вбудоване доповнення команд.
        if [[ -z $text ]]; then
            cmd=
            used=E
            __zmc_cp -E || __zmc_cp -D || __zmc_spec=
        elif __zmc_cp -I; then
            used=I
        else
            __zmc_spec=
            used=command
            local IFS=$'\n'
            case $text in
                \$* | \~*) __zmc_bash_default "$text" ;;
                */*) COMPREPLY=($(compgen -d -- "$text") $(compgen -A file -- "$text" | while read -r f; do [[ -x $f && ! -d $f ]] && printf '%s\n' "$f"; done))
                     opts[filenames]=1 ;;
                *) COMPREPLY=($(compgen -c -- "$text")) ;;
            esac
            unset IFS
        fi
    else
        __zmc_find_spec "$cmd" || __zmc_spec=
        used=spec
    fi

    local tries=0
    if [[ -n $__zmc_spec ]]; then
        local rc prevspec
        while :; do
            eval "__zmc_parse_spec $__zmc_spec"
            COMPREPLY=()
            rc=0
            if [[ -n $__zmc_spec_F ]]; then
                # Функція може друкувати прямо в термінал (Cobra ActiveHelp, помилки):
                # перехопити, щоб не зіпсувати відповідь, і віддати окремим полем.
                "$__zmc_spec_F" "$cmd" "$text" "$prev" >"$__zmc_tmp.out" 2>"$__zmc_tmp.err"
                rc=$?
                local __x
                IFS= read -r -d '' __x <"$__zmc_tmp.out"; printed+=$__x
                IFS= read -r -d '' __x <"$__zmc_tmp.err"; errout+=$__x
            fi
            # 124 — функція довантажила специфікацію: шукати знову (bash робить так
            # само в programmable_completions).
            if ((rc == 124 && tries++ < 10)); then
                prevspec=$__zmc_spec
                __zmc_copts=()
                if [[ $used == E ]]; then
                    __zmc_cp -E || __zmc_cp -D || break
                elif [[ $used == I ]]; then
                    __zmc_cp -I || break
                else
                    __zmc_find_spec "$cmd" || break
                fi
                continue
            fi
            break
        done
        local IFS=$'\n'
        local -a extra=()
        if ((${#__zmc_spec_actions[@]})) || [[ -n $__zmc_spec_G$__zmc_spec_W ]]; then
            local -a cg=("${__zmc_spec_actions[@]}")
            [[ -n $__zmc_spec_G ]] && cg+=(-G "$__zmc_spec_G")
            [[ -n $__zmc_spec_W ]] && cg+=(-W "$__zmc_spec_W")
            extra=($(compgen "${cg[@]}" -- "$text" 2>/dev/null))
        fi
        # Дія над файлами чи каталогами (`complete -f`, `-d`, `-A file`) —
        # варіанти імена файлів, як rl_filename_completion_desired у bash (B-158).
        local __zmc_a
        for __zmc_a in "${__zmc_spec_actions[@]}"; do
            case $__zmc_a in -[a-zA-Z]*[fd]* | -f | -d | file | directory) opts[filenames]=1 ;; esac
        done
        if [[ -n $__zmc_spec_C ]]; then
            extra+=($(eval "$__zmc_spec_C" '"$cmd" "$text" "$prev"' 2>/dev/null))
        fi
        COMPREPLY=("${extra[@]}" "${COMPREPLY[@]}")
        unset IFS
        # -X: фільтр за шаблоном; & — поточне слово; ! — інверсія.
        if [[ -n $__zmc_spec_X ]]; then
            local pat=${__zmc_spec_X//&/$text} neg=0 m
            [[ $pat == !* ]] && neg=1 pat=${pat#!}
            local -a kept=()
            for m in "${COMPREPLY[@]}"; do
                if [[ $m == $pat ]]; then ((neg)) && kept+=("$m"); else ((neg)) || kept+=("$m"); fi
            done
            COMPREPLY=("${kept[@]}")
        fi
        if [[ -n $__zmc_spec_P$__zmc_spec_S ]]; then
            local i
            for i in "${!COMPREPLY[@]}"; do COMPREPLY[i]=$__zmc_spec_P${COMPREPLY[i]}$__zmc_spec_S; done
        fi
        local o
        for o in "${__zmc_spec_opts[@]}"; do opts[$o]=1; done
        for o in "${!__zmc_copts[@]}"; do opts[$o]=${__zmc_copts[$o]}; done
        # Запасні джерела після функції (bash: pcomp + bashline.c).
        [[ ${opts[plusdirs]} == 1 ]] && __zmc_files "$text" -d
        if ((${#COMPREPLY[@]} == 0)) && [[ ${opts[dirnames]} == 1 ]]; then
            __zmc_files "$text" -d
            opts[filenames]=1
        fi
        if ((${#COMPREPLY[@]} == 0)) && [[ ${opts[bashdefault]} == 1 ]]; then
            __zmc_bash_default "$text"
        fi
        if ((${#COMPREPLY[@]} == 0)) && [[ ${opts[default]} == 1 ]]; then
            __zmc_files "$text"
            opts[filenames]=1
        fi
    elif [[ $used == spec ]]; then
        # Нема жодної специфікації: стандартне доповнення bash, потім файли.
        __zmc_bash_default "$text"
        ((${#COMPREPLY[@]})) || { __zmc_files "$text"; opts[filenames]=1; }
    fi

    # Каталог — з `/`, як `mark-directories` readline: перевірити це може лише
    # хост табору, і поки ми ще в каталозі доповнення (SH-7.3).
    if [[ ${opts[filenames]} == 1 || ${opts[dirnames]} == 1 || ${opts[default]} == 1 || ${opts[plusdirs]} == 1 ]]; then
        local __zmc_i __zmc_c
        for __zmc_i in "${!COMPREPLY[@]}"; do
            __zmc_c=${COMPREPLY[__zmc_i]}
            [[ $__zmc_c != */ && -d ${__zmc_c/#\~/$HOME} ]] && COMPREPLY[__zmc_i]=$__zmc_c/
        done
    fi

    local ms
    ms=$(( (${EPOCHREALTIME/[.,]/} - ${t0/[.,]/}) ))
    builtin cd -- "$PWD_SAVE" 2>/dev/null
    OLDPWD=$OLDPWD_SAVE

    # Позиція початку слова в байтах.
    local wbs
    pre=${line:0:__zmc_ws}
    __zmc_blen "$pre"
    wbs=$__zmc_len

    REPLY='{"line":'
    __zmc_json "$line"
    REPLY+=',"point":'$bpoint',"word":'
    __zmc_json "$text"
    REPLY+=',"word_start":'$wbs',"quote":'
    __zmc_json "$__zmc_qc"
    REPLY+=',"cmd":'
    __zmc_json "$cmd"
    REPLY+=',"via":'
    __zmc_json "$used"
    REPLY+=',"spec":'
    __zmc_json "$__zmc_spec"
    REPLY+=',"retries_124":'$tries',"comp_words":['
    local w sep=
    for w in "${words0[@]}"; do REPLY+=$sep; sep=,; __zmc_json "$w"; done
    REPLY+='],"comp_cword":'$cword0',"candidates":['
    sep=
    # Повтори прибираються, як у readline; порядок — як дала функція (readline
    # сортує сам, якщо нема -o nosort).
    local -A seen=()
    for w in "${COMPREPLY[@]}"; do
        [[ -n ${seen["x$w"]} ]] && continue
        seen["x$w"]=1
        REPLY+=$sep; sep=,; __zmc_json "$w"
    done
    REPLY+='],"options":{'
    sep=
    for w in filenames nospace dirnames default bashdefault plusdirs noquote nosort fullquote; do
        REPLY+=$sep'"'$w'":'
        [[ ${opts[$w]} == 1 ]] && REPLY+=true || REPLY+=false
        sep=,
    done
    REPLY+='},"printed":'
    __zmc_json "$printed"
    REPLY+=',"stderr":'
    __zmc_json "$errout"
    REPLY+=',"ms":'$((ms / 1000)).$(printf '%03d' $((ms % 1000)))',"error":'
    if [[ -n $err ]]; then __zmc_json "$err"; else REPLY+=null; fi
    REPLY+='}'
    printf '%s\n' "$REPLY"
    command rm -f -- "$__zmc_tmp.out" "$__zmc_tmp.err" "$__zmc_tmp.spec"
    unset COMP_LINE COMP_POINT COMP_CWORD COMP_TYPE COMP_KEY COMP_WORDS COMPREPLY
}


# Чи рядок повний (SPEC shell-layer SL-5.6): `bash -n` над рядком у чистому
# bash. Неповний — повідомлення про несподіваний кінець файла, або рядок
# закінчується `\`, що екранує кінець рядка: поза лапками й поза коментарем
# (`bash -n` такий рядок пропускає). Синтаксична помилка в повному рядку — не
# неповнота: рядок іде bash, і той скаже своє. `extglob` увімкнено, щоб
# шаблон `!(…)` не здавався помилкою.
__zmc_line_complete() {
    local line=$1 err
    err=$(LC_ALL=C command bash --norc -n -O extglob -c "$line" 2>&1 >/dev/null)
    case $err in
        *'unexpected EOF while looking for matching'* | *'unexpected end of file'* | *'delimited by end-of-file'*) return 1 ;;
    esac
    # `\` у кінці: рядок проходиться зліва направо з лапками bash — одинарні
    # (усередині нічого не екранується), подвійні й `$'…'` (усередині `\`
    # екранує наступний знак) — і коментарем від `#` на початку слова поза
    # лапками до переводу рядка. Лапки вже збалансовані (`bash -n` це перевірив),
    # тож неповним рядок робить лише `\` в останньому знаку поза ними.
    local i c n=${#line} quote= prev=' '
    for ((i = 0; i < n; i++)); do
        c=${line:i:1}
        case $quote in
            "'")
                [[ $c == "'" ]] && quote=
                ;;
            '#')
                [[ $c == $'\n' ]] && quote=
                ;;
            '"' | '$')
                if [[ $c == '\' ]]; then
                    ((i++))
                elif [[ $quote == '"' && $c == '"' ]] || [[ $quote == '$' && $c == "'" ]]; then
                    quote=
                fi
                ;;
            *)
                case $c in
                    \\) ((i == n - 1)) && return 1; ((i++)); c=x ;;
                    "'") quote="'" ;;
                    '"') quote='"' ;;
                    '$') [[ ${line:i+1:1} == "'" ]] && { quote='$'; ((i++)); } ;;
                    '#') [[ $prev == [[:space:]\;\&\|\(\)\<\>] ]] && quote='#' ;;
                esac
                ;;
        esac
        prev=$c
    done
    return 0
}
