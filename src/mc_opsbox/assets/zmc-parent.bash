# zmc-parent.bash — цикл запитів Parent shell (SPEC §37 SH-3.4).
#
# Parent shell — прихований інтерактивний bash сесії зі станом валізи. Сам нічого
# з набраного людиною не виконує: доповнення рахується в його форку, команди йдуть
# окремими Runs, які беруть знімок його стану.
#
# Запит (PT-2.27) — номер, вид, кількість полів і поля, кожне закінчене NUL; цикл
# читає його цілим, перш ніж розбирати вид, тож запит невідомого виду не зсуває
# наступних. Відповідь — записи (PT-2.24): номер запиту, вид (`pid`, `reply`,
# `killed`), довжина вмісту в байтах, вміст, NUL. Невідомий вид — запис `reply`
# з порожнім вмістом. Перед першим запитом Parent друкує `ZMC-READY` і NUL: усе,
# що надрукував `.bashrc`, — до цього.
#   c РЯДОК ПОЗИЦІЯ КАТАЛОГ — доповнення (позиція в байтах): запис `pid` з номером
#                             форку, далі `reply` з JSON або `killed`;
#   n РЯДОК                 — `+` і тіло функції з рядком (аліаси розкриті) або `-`;
#   r N ІМ'Я…               — для кожного імені «ім'я<TAB>тип<TAB>шлях<TAB>справжній»;
#                             функція — далі її тіло між `---body` і `---end`;
#   v ІМ'Я                  — `+` і значення змінної або `-`;
#   e                       — змінні: «ім'я=значення», кожне закінчене 0x1E;
#   h РЯДОК                 — дописати рядок в історію (`history -s`, `history -a`);
#   p РЯДОК                 — розбір рядка з Prompt (SL-5.6, SPEC prompt-commitment
#                             PC-4): знак і рядок після розширення історії — `+`
#                             повний, `-` неповний, `p` лише показати (`:p`), `!` —
#                             помилка розширення з текстом bash;
#   q                       — вийти.

# Тіло функції з рядком, як його надрукує `declare -f`: аліаси (зокрема ланцюжки й
# `alias s='sudo '`) розкриває сам bash під час читання. Рядок перед цим пройшов
# `bash -n`: у ньому нема `}`, що закрив би функцію раніше, тож eval лише означує.
__zmc_normalize() {
    shopt -s expand_aliases
    unset -f __zmc_probe
    eval "__zmc_probe() { $1"$'\n'"}" 2>/dev/null || return 1
    local body
    body=$(declare -f __zmc_probe) || return 1
    unset -f __zmc_probe
    body=${body#*$'\n'}
    body=${body#*$'\n'}
    printf '%s' "${body%$'\n'\}}"
}

__zmc_resolve() {
    local n t p r
    for n in "$@"; do
        t=$(builtin type -t -- "$n" 2>/dev/null)
        p=$(builtin type -P -- "$n" 2>/dev/null)
        r=
        [[ -n $p ]] && r=$(command realpath -- "$p" 2>/dev/null)
        printf '%s\t%s\t%s\t%s\n' "$n" "${t:-none}" "$p" "$r"
        if [[ $t == function ]]; then
            echo ---body
            declare -f -- "$n" | command sed '1,2d;$d'
            echo ---end
        fi
    done
}

# Змінні людини (`e`) — у `__zmc_envs`: скалярні, крім службових `__zmc_*`;
# значення з роздільником записів (0x1E) пропускається — його не передати.
# Без підоболонки: її `BASHPID` і `BASH_SUBSHELL` — не ті, що в Parent.
__zmc_env() {
    local __zmc_n
    __zmc_envs=
    for __zmc_n in $(compgen -v); do
        [[ $__zmc_n == __zmc_* ]] && continue
        [[ ${!__zmc_n@a} == *[aA]* ]] && continue
        [[ ${!__zmc_n} == *$'\x1e'* ]] && continue
        __zmc_envs+=$__zmc_n=${!__zmc_n}$'\x1e'
    done
}

# Запис відповіді (PT-2.24): номер запиту $1, вид $2, вміст $3 — одним `printf`.
# Parent пише сам, по одному, тож запис може бути будь-якої довжини.
__zmc_put() {
    local __zmc_len
    __zmc_blen "$3"
    printf '%s\0%s\0%s\0%s\0' "$1" "$2" "$__zmc_len" "$3"
}

# `history -p` бере слова вже без лапок і одинарних лапок не шанує, а рядок
# readline шанує: `!` в одинарних лапках — сам знак. Не шанує він і винятків,
# які bash робить для свого вводу (`bash_history_inhibit_expansion`,
# `bashhist.c`): `[!…]`, `${!…}` і `!(…)` з `extglob`. Такий `!` ховається за
# знаком 0x01 до розширення й повертається після (PC-4.4). Одинарні лапки —
# лише поза подвійними (апостроф у подвійних нічого не лапкує, як у
# readline); `\` поза одинарними екранує наступний знак. Результат — у
# `__zmc_out`.
__zmc_hist_mask() {
    local __zmc_s=$1 __zmc_i __zmc_c __zmc_q= __zmc_rest __zmc_before
    __zmc_out=
    for ((__zmc_i = 0; __zmc_i < ${#__zmc_s}; __zmc_i++)); do
        __zmc_c=${__zmc_s:__zmc_i:1}
        if [[ $__zmc_q == "'" ]]; then
            [[ $__zmc_c == "'" ]] && __zmc_q=
            [[ $__zmc_c == '!' ]] && __zmc_c=$'\x01'
        elif [[ $__zmc_c == '\' ]]; then
            __zmc_out+=$__zmc_c
            ((__zmc_i++))
            __zmc_c=${__zmc_s:__zmc_i:1}
        elif [[ $__zmc_c == '!' ]]; then
            __zmc_rest=${__zmc_s:__zmc_i+1}
            __zmc_before=${__zmc_s:0:__zmc_i}
            if [[ ($__zmc_before == *'[' && $__zmc_rest == *']'*) || ($__zmc_before == *'${' && $__zmc_rest == *'}'*) ]] \
                || { shopt -q extglob && [[ $__zmc_rest == '('*')'* ]]; }; then
                __zmc_c=$'\x01'
            fi
        elif [[ $__zmc_q == '"' ]]; then
            [[ $__zmc_c == '"' ]] && __zmc_q=
        elif [[ $__zmc_c == "'" || $__zmc_c == '"' ]]; then
            __zmc_q=$__zmc_c
        fi
        __zmc_out+=$__zmc_c
    done
}

# Розбір рядка з Prompt (SPEC prompt-commitment PC-4.1): розширення історії
# робить сам bash (`history -p`) над історією валізи, дочитаною з файла, — і
# лише якщо людина його не вимкнула (`set +H`); повноту рахує вже над
# розширеним рядком. `history -p` не каже, чи був модифікатор `:p`: рядок
# «лише показати», коли в ньому є `:p` і розширення без усіх `:p` дає той
# самий текст — модифікатор тексту не міняє, а буквальне `:p` міняє (PC-4.4).
# Результат — у `__zmc_out`.
__zmc_parse() {
    local __zmc_line=$1 __zmc_err=$__zmc_tmpdir/history.$$ __zmc_bare __zmc_masked
    if [[ $- == *H* ]]; then
        builtin history -n 2>/dev/null
        __zmc_hist_mask "$1"
        __zmc_masked=$__zmc_out
        if ! __zmc_line=$(builtin history -p -- "$__zmc_masked" 2>"$__zmc_err"); then
            __zmc_line=$(<"$__zmc_err")
            command rm -f -- "$__zmc_err"
            __zmc_line=${__zmc_line##*history: }
            __zmc_line=${__zmc_line//$'\x01'/!}
            __zmc_out="!${__zmc_line:-$1: history expansion failed}"
            return
        fi
        command rm -f -- "$__zmc_err"
        if [[ $__zmc_masked == *:p* ]] && __zmc_bare=$(builtin history -p -- "${__zmc_masked//:p/}" 2>/dev/null) && [[ $__zmc_bare == "$__zmc_line" ]]; then
            __zmc_out="p${__zmc_line//$'\x01'/!}"
            return
        fi
        __zmc_line=${__zmc_line//$'\x01'/!}
    fi
    if __zmc_line_complete "$__zmc_line"; then __zmc_out="+$__zmc_line"; else __zmc_out="-$__zmc_line"; fi
}

# Локальні змінні циклу — з префіксом `__zmc_`: інакше вони затінили б
# однойменні змінні людини (`a`, `out`) у відповідях `v` і `e`.
__zmc_loop() {
    local __zmc_no __zmc_op __zmc_count __zmc_i __zmc_f __zmc_a __zmc_pid __zmc_out __zmc_cmd __zmc_pre __zmc_envs
    local -a __zmc_args
    printf 'ZMC-READY\0'
    while IFS= read -r -d '' __zmc_no && IFS= read -r -d '' __zmc_op && IFS= read -r -d '' __zmc_count; do
        # Запит цілим (PT-2.27): усі поля — до розбору виду.
        [[ $__zmc_count =~ ^[0-9]+$ ]] || __zmc_count=0
        __zmc_args=()
        for ((__zmc_i = 0; __zmc_i < __zmc_count; __zmc_i++)); do
            IFS= read -r -d '' __zmc_f || return 0
            __zmc_args+=("$__zmc_f")
        done
        __zmc_a=${__zmc_args[0]-}
        case $__zmc_op in
            q) return 0 ;;
            c)
                # Ліниве завантаження специфікації — у батькові, щоб кеш жив між
                # запитами; сама функція доповнення — у форку.
                __zmc_bytes "$__zmc_a" "${__zmc_args[1]-}"
                read -r __zmc_cmd _ <<<"$__zmc_pre"
                if [[ -n $__zmc_cmd ]] && ! complete -p -- "$__zmc_cmd" &>/dev/null; then
                    if declare -F _comp_load &>/dev/null; then
                        _comp_load -- "$__zmc_cmd" &>/dev/null
                    elif declare -F __load_completion &>/dev/null; then
                        __load_completion "$__zmc_cmd" &>/dev/null
                    fi
                fi
                __zmc_out=$__zmc_tmpdir/complete.$$
                (__zmc_complete "$__zmc_a" "${__zmc_args[1]-}" "${__zmc_args[2]-}" 9 >"$__zmc_out") </dev/null 2>/dev/null &
                __zmc_pid=$!
                __zmc_put "$__zmc_no" pid "$__zmc_pid"
                # Форк, убитий сигналом (скасування, PT-4.4), — запис `killed`.
                wait "$__zmc_pid"
                if (($? < 128)) && [[ -s $__zmc_out ]]; then
                    __zmc_put "$__zmc_no" reply "$(<"$__zmc_out")"
                else
                    __zmc_put "$__zmc_no" killed ''
                fi
                command rm -f -- "$__zmc_out"
                ;;
            n)
                if __zmc_out=$(__zmc_normalize "$__zmc_a"); then __zmc_put "$__zmc_no" reply "+$__zmc_out"; else __zmc_put "$__zmc_no" reply -; fi
                ;;
            r)
                __zmc_put "$__zmc_no" reply "$(__zmc_resolve "${__zmc_args[@]:1}")"
                ;;
            v)
                if [[ $__zmc_a =~ ^[A-Za-z_][A-Za-z0-9_]*$ && -v $__zmc_a ]]; then __zmc_put "$__zmc_no" reply "+${!__zmc_a}"; else __zmc_put "$__zmc_no" reply -; fi
                ;;
            e)
                __zmc_env
                __zmc_put "$__zmc_no" reply "$__zmc_envs"
                ;;
            h)
                builtin history -s -- "$__zmc_a"
                builtin history -a
                __zmc_put "$__zmc_no" reply ''
                ;;
            p)
                __zmc_parse "$__zmc_a"
                __zmc_put "$__zmc_no" reply "$__zmc_out"
                ;;
            *) __zmc_put "$__zmc_no" reply '' ;;
        esac
    done
}
