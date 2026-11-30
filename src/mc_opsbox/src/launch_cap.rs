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
        let mut env = Vec::new();
        for var in params.get_env()?.iter() {
            env.push((convert::text(var.get_name()?)?, convert::text(var.get_value()?)?));
        }
        let cwd = os_path(params.get_cwd()?);
        let capture = params.get_capture_stdout();
        let output = blocking(move || {
            std::process::Command::new(&program)
                .args(&args)
                .envs(env)
                .current_dir(&cwd)
                .stdin(std::process::Stdio::null())
                .stdout(if capture { std::process::Stdio::piped() } else { std::process::Stdio::null() })
                .stderr(std::process::Stdio::piped())
                .output()
                .map_err(mc_vfs::VfsError::from)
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
