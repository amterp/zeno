//! This machine standing in for the far one in tests: the same shell, no ssh.

use crate::remote::Far;

pub(crate) struct Here;

impl Far for Here {
    fn host(&self) -> &'static str {
        "here"
    }

    fn shell_on(&self, script: &str, input: &[u8]) -> Result<String, String> {
        use std::io::Write as _;
        let mut child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .map_err(|error| error.to_string())?;
        let mut stdin = child.stdin.take().expect("stdin was piped");
        let input = input.to_vec();
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let output = child.wait_with_output().map_err(|error| error.to_string())?;
        writer.join().expect("the writer does not panic").map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!("the script exited with {}", output.status));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}
