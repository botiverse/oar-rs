//! Launch the same standalone protocol peer on Unix and Windows.
use std::{fs, path::Path};

/// Write a script that can be launched at once.
///
/// Tests run in parallel, and a process that another test forks holds every
/// descriptor of this one until it calls exec. If that includes a script still
/// open for writing, Linux refuses to run the script with ETXTBSY. So a child
/// writes it, and this process never has it open.
#[cfg(unix)]
pub fn script(path: &Path, text: &str) {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 700 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = writer.stdin.take().unwrap();
    input.write_all(text.as_bytes()).unwrap();
    drop(input);
    assert!(writer.wait().unwrap().success());
}

pub fn executable(dir: &Path, source: &str) -> std::path::PathBuf {
    fs::write(dir.join("peer.mjs"), source).unwrap();
    #[cfg(windows)]
    let path = {
        let path = dir.join("peer.cmd");
        fs::write(&path, r#"@node "%~dp0\peer.mjs" %*"#).unwrap();
        path
    };
    #[cfg(unix)]
    let path = {
        let path = dir.join("peer");
        script(
            &path,
            "#!/bin/sh\nexec node \"$(dirname \"$0\")/peer.mjs\" \"$@\"\n",
        );
        path
    };
    path
}
