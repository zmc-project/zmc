# zmc-run.bash — старт Run (SPEC §37 SH-4.2).
#
# bash Run (`bash --norc --noprofile`, нова сесія, свій термінал) бере знімок
# стану Parent shell — змінні, функції, аліаси, опції, — поверх нього ставить
# службове середовище і виконує рядок команди. Це «форк Parent shell» у сенсі
# DR-105: прямий fork() Parent не дав би нової сесії й керуючого термінала.
#
# Вхід — змінні середовища: ZMC_STATE (знімок), ZMC_RUN_DIR (каталог), ZMC_CMD (рядок),
# ZMC_NESTED_RC (rcfile вкладеного bash), ZMC_KEEP (імена всього, що поставив
# Opsbox). Таблиця змінних — SPEC §43.1.

# Своє середовище Run — після знімка: усе, що поставив Opsbox (`ZMC_KEEP`),
# знімок не перекриває. Перелік приходить разом із самими змінними, тож не
# розходиться з ними.
__zmc_keep=
for __zmc_v in $ZMC_KEEP; do
    __zmc_keep+="$(declare -p "$__zmc_v");"
done
source "$ZMC_STATE" 2>/dev/null
eval -- "$__zmc_keep"
unset __zmc_keep __zmc_v ZMC_KEEP
# Знімок Parent перекриває `PATH` (абсолютний `PATH` у `.bashrc`): каталог
# `zmc-cmd` версії — попереду знову, а порожні елементи — геть, завжди й тим
# самим тілом правила RE-6.1, що Shell і lscode (`ZMC_PATH_RULE` —
# `SH_PREPEND`, host-rule HR-1.1).
eval -- "$ZMC_PATH_RULE"
zmc_path ${ZMC_CMD_DIR:+"$ZMC_CMD_DIR"}
unset -f zmc_path
unset ZMC_CMD_DIR ZMC_PATH_RULE
builtin cd -- "$ZMC_RUN_DIR" 2>/dev/null
set +o history +o monitor 2>/dev/null

# gpg питає пароль на терміналі Run.
export GPG_TTY=$(tty)

# Вкладений bash для роботи в сесії — зі `shellrc` і історією валізи (SH-6.6).
bash() {
    if (($# == 0)) && [[ -t 0 && -n $ZMC_NESTED_RC ]]; then
        command bash --rcfile "$ZMC_NESTED_RC"
    else
        command bash "$@"
    fi
}

# Сам рядок виконує `bash -c` після цього скрипта (`run_args`): помилки
# команди — від імені `bash`, а не цього файла.
__zmc_cmd=$ZMC_CMD
unset ZMC_STATE ZMC_RUN_DIR ZMC_CMD
