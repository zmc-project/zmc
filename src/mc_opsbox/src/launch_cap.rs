//! Capability `Launch` сесії (SPEC §38 SC-9.1): запуски поза Runner (P-8.3).

use mc_proto::convert;
use mc_proto::opsbox_capnp::launch;

use crate::server::LaunchImpl;
use crate::vfs_calls::{blocking, os_path, put};

impl launch::Server for LaunchImpl {
    async fn run(
        self: capnp::capability::Rc<Self>,
        params: launch::RunParams,
        mut results: launch::RunResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let program = os_path(params.get_program()?);
        let mut args = Vec::new();
        for arg in params.get_args()?.iter() {
            args.push(os_path(arg?).into_os_string());
        }
        let cwd = os_path(params.get_cwd()?);
        let capture = params.get_capture_stdout();
        let output = blocking(move || {
            let mut command = std::process::Command::new(&program);
            command
                .args(&args)
                .current_dir(&cwd)
                .stdin(std::process::Stdio::null())
                .stdout(if capture { std::process::Stdio::piped() } else { std::process::Stdio::null() })
                .stderr(std::process::Stdio::piped());
            output_bounded(command)
        })
        .await;
        put(results.get().init_result(), output, |mut out, output| {
            out.set_stdout(&output.stdout);
            out.set_stderr(&output.stderr);
            if let Some(code) = output.status.code() {
                out.set_code(code);
                out.set_has_code(true);
            }
        });
        Ok(())
    }

    async fn describe_file(
        self: capnp::capability::Rc<Self>,
        params: launch::DescribeFileParams,
        mut results: launch::DescribeFileResults,
    ) -> Result<(), capnp::Error> {
        let path = os_path(params.get()?.get_path()?);
        let text = blocking(move || mc_ext::ext_ini::try_describe_file(&path).map_err(mc_vfs::VfsError::from)).await;
        let mut out = results.get().init_result();
        match text {
            Ok(text) => out.set_ok(text.as_str())?,
            Err(err) => convert::write_error(out.init_err(), &err),
        }
        Ok(())
    }
}

/// Межа stderr у відповіді `Launch.run`: разом зі stdout повідомлення
/// лишається під межею обходу Cap'n Proto.
const STDERR_LIMIT: usize = 4 * 1024 * 1024;

/// Вивід програми, що йде однією відповіддю RPC (P-5.3): stdout не більший за
/// `DATA_LIMIT`, stderr — за `STDERR_LIMIT`. Більше — процес геть і відмова,
/// а не повідомлення, що рве з'єднання вікна (R-54).
fn output_bounded(mut command: std::process::Command) -> Result<std::process::Output, mc_vfs::VfsError> {
    use std::io::Read as _;
    let mut child = command.spawn()?;
    let pid = child.id() as libc::pid_t;
    // Потік, що перевищив межу, вбиває процес: інакше той, заблокований на
    // повному каналі, не закрив би другого, і читання стояло б.
    let read = move |pipe: Option<Box<dyn std::io::Read + Send>>, limit: usize| -> std::io::Result<(Vec<u8>, bool)> {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            pipe.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        }
        let over = bytes.len() > limit;
        if over {
            // SAFETY: сигнал власному дочірньому процесу, ще не дочеканому.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        Ok((bytes, over))
    };
    let stderr: Option<Box<dyn std::io::Read + Send>> = child.stderr.take().map(|pipe| Box::new(pipe) as _);
    let errors = std::thread::spawn(move || read(stderr, STDERR_LIMIT));
    let stdout: Option<Box<dyn std::io::Read + Send>> = child.stdout.take().map(|pipe| Box::new(pipe) as _);
    let out = read(stdout, mc_proto::DATA_LIMIT);
    let err = errors.join().unwrap_or_else(|_| Err(std::io::Error::other("stderr reader panicked")));
    let status = child.wait()?;
    let ((stdout, out_over), (stderr, err_over)) = (out?, err?);
    if out_over || err_over {
        let (what, limit) = if out_over { ("output", mc_proto::DATA_LIMIT) } else { ("error output", STDERR_LIMIT) };
        return Err(mc_vfs::VfsError::Io(format!("The program's {what} is too large: more than {limit} bytes")));
    }
    Ok(std::process::Output { status, stdout, stderr })
}
