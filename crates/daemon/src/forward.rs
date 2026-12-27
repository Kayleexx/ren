use std::{
    ffi::OsString,
    io,
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Command, ExitCode},
    thread,
};

pub(crate) fn run(arguments: Vec<OsString>) -> ExitCode {
    match forward(arguments) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("Ren could not set up package downloads: {error}");
            ExitCode::FAILURE
        }
    }
}

fn forward(arguments: Vec<OsString>) -> io::Result<u8> {
    let [socket, port, program, rest @ ..] = arguments.as_slice() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let port: u16 = port
        .to_str()
        .and_then(|port| port.parse().ok())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let socket = PathBuf::from(socket);
    thread::spawn(move || {
        for client in listener.incoming().flatten() {
            if let Ok(proxy) = UnixStream::connect(&socket) {
                let _ = join(client, proxy);
            }
        }
    });
    let status = Command::new(program).args(rest).status()?;
    Ok(status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1))
}

fn join(client: TcpStream, proxy: UnixStream) -> io::Result<()> {
    let (mut from_client, mut to_proxy) = (client.try_clone()?, proxy.try_clone()?);
    let (mut to_client, mut from_proxy) = (client, proxy);
    thread::spawn(move || {
        let _ = io::copy(&mut from_client, &mut to_proxy);
        let _ = to_proxy.shutdown(Shutdown::Write);
    });
    thread::spawn(move || {
        let _ = io::copy(&mut from_proxy, &mut to_client);
        let _ = to_client.shutdown(Shutdown::Write);
    });
    Ok(())
}
