//! Secure local transport primitives for the background service.
//!
//! This module deliberately contains no GTK or account data. The socket protocol
//! itself is implemented by `wire`; this layer only owns filesystem and peer
//! authentication rules.

#[cfg(unix)]
pub mod unix {
    use std::{
        fs::{self, File, OpenOptions},
        io::{self, BufRead, BufReader, Write},
        os::unix::{
            fs::PermissionsExt,
            io::{AsRawFd, RawFd},
            net::UnixStream,
        },
        path::{Path, PathBuf},
        sync::mpsc,
        thread::{self, JoinHandle},
    };

    pub const SOCKET_NAME: &str = "monogram-service.sock";
    pub const LOCK_NAME: &str = "monogram-service.lock";

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RuntimePaths {
        pub directory: PathBuf,
        pub socket: PathBuf,
        pub lock: PathBuf,
    }

    pub fn runtime_paths() -> io::Result<RuntimePaths> {
        let directory = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set"))?
            .join("monogram");
        Ok(RuntimePaths {
            socket: directory.join(SOCKET_NAME),
            lock: directory.join(LOCK_NAME),
            directory,
        })
    }

    pub fn prepare_runtime_directory(path: &Path) -> io::Result<()> {
        fs::create_dir_all(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    pub fn bind_socket(path: &Path) -> io::Result<std::os::unix::net::UnixListener> {
        if let Ok(metadata) = fs::symlink_metadata(path) {
            if metadata.file_type().is_symlink()
                || metadata.permissions().mode() & libc::S_IFMT != libc::S_IFSOCK
            {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "refusing to replace non-socket service path",
                ));
            }
            fs::remove_file(path)?;
        }
        let listener = std::os::unix::net::UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    pub fn acquire_lock(path: &Path) -> io::Result<File> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .open(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        // The lock remains recoverable after an unclean process exit. The
        // kernel releases the advisory lock when the owning descriptor closes.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(
                io::Error::last_os_error().raw_os_error().unwrap_or(libc::EWOULDBLOCK),
            ));
        }
        Ok(file)
    }

    pub struct PrimaryInstance {
        paths: RuntimePaths,
        _lock: File,
        listener: std::os::unix::net::UnixListener,
    }

    impl PrimaryInstance {
        pub fn bind(paths: RuntimePaths) -> io::Result<Self> {
            prepare_runtime_directory(&paths.directory)?;
            let lock = acquire_lock(&paths.lock)?;
            let listener = match bind_socket(&paths.socket) {
                Ok(listener) => listener,
                Err(error) => {
                    let _ = fs::remove_file(&paths.lock);
                    return Err(error);
                }
            };
            Ok(Self {
                paths,
                _lock: lock,
                listener,
            })
        }

        pub fn listener(&self) -> &std::os::unix::net::UnixListener {
            &self.listener
        }
    }

    impl Drop for PrimaryInstance {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.paths.socket);
            let _ = fs::remove_file(&self.paths.lock);
        }
    }

    pub enum Endpoint {
        Primary(PrimaryInstance),
        Client(UnixStream),
    }

    pub fn attach_or_bind(paths: RuntimePaths) -> io::Result<Endpoint> {
        match connect(&paths.socket) {
            Ok(stream) => Ok(Endpoint::Client(stream)),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::BrokenPipe
                ) =>
            {
                Ok(Endpoint::Primary(PrimaryInstance::bind(paths)?))
            }
            Err(error) => Err(error),
        }
    }

    pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
        peer_uid_fd(stream.as_raw_fd())
    }

    fn peer_uid_fd(fd: RawFd) -> io::Result<u32> {
        let mut credentials = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: credentials and length are valid writable buffers for SO_PEERCRED.
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut length,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        if length as usize != std::mem::size_of::<libc::ucred>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected SO_PEERCRED size",
            ));
        }
        Ok(credentials.uid)
    }

    pub fn same_user(stream: &UnixStream) -> io::Result<bool> {
        Ok(peer_uid(stream)? == unsafe { libc::geteuid() })
    }

    pub fn connect(path: &Path) -> io::Result<UnixStream> {
        let stream = UnixStream::connect(path)?;
        if !same_user(&stream)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "service socket belongs to another user",
            ));
        }
        Ok(stream)
    }

    pub fn accept_authenticated(
        listener: &std::os::unix::net::UnixListener,
    ) -> io::Result<UnixStream> {
        let (stream, _) = listener.accept()?;
        if !same_user(&stream)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "client socket peer belongs to another user",
            ));
        }
        Ok(stream)
    }

    pub fn send_frame(stream: &mut UnixStream, frame: &str) -> io::Result<()> {
        if frame.contains('\n') || frame.contains('\r') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "wire frames must not contain line breaks",
            ));
        }
        stream.write_all(frame.as_bytes())?;
        stream.write_all(b"\n")?;
        stream.flush()
    }

    pub fn receive_frame(reader: &mut BufReader<UnixStream>) -> io::Result<Option<String>> {
        let mut frame = String::new();
        match reader.read_line(&mut frame)? {
            0 => Ok(None),
            _ => {
                if frame.len() > 4 * 1024 * 1024 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "wire frame exceeds 4 MiB",
                    ));
                }
                let frame = frame.strip_suffix('\n').unwrap_or(&frame);
                let frame = frame.strip_suffix('\r').unwrap_or(frame);
                Ok(Some(frame.to_owned()))
            }
        }
    }

    pub fn spawn_socket_pumps(
        stream: UnixStream,
        outgoing: mpsc::Receiver<String>,
        incoming: mpsc::Sender<String>,
    ) -> io::Result<(JoinHandle<()>, JoinHandle<()>)> {
        let reader_stream = stream.try_clone()?;
        let reader = thread::Builder::new()
            .name("monogram-socket-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(reader_stream);
                while let Ok(Some(frame)) = receive_frame(&mut reader) {
                    if incoming.send(frame).is_err() {
                        break;
                    }
                }
            })?;
        let writer = thread::Builder::new()
            .name("monogram-socket-writer".into())
            .spawn(move || {
                let mut stream = stream;
                while let Ok(frame) = outgoing.recv() {
                    if send_frame(&mut stream, &frame).is_err() {
                        break;
                    }
                }
            })?;
        Ok((reader, writer))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{
            os::unix::net::UnixListener,
            sync::Mutex,
            time::{SystemTime, UNIX_EPOCH},
        };

        static ENV_LOCK: Mutex<()> = Mutex::new(());

        fn temp_dir() -> PathBuf {
            let suffix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            std::env::temp_dir().join(format!("monogram-service-test-{suffix}"))
        }

        #[test]
        fn runtime_directory_and_socket_have_private_modes() {
            let root = temp_dir();
            prepare_runtime_directory(&root).unwrap();
            assert_eq!(fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
            let socket = root.join("service.sock");
            let listener = bind_socket(&socket).unwrap();
            assert_eq!(fs::metadata(&socket).unwrap().permissions().mode() & 0o777, 0o600);
            drop(listener);
            fs::remove_file(socket).unwrap();
            fs::remove_dir(root).unwrap();
        }

        #[test]
        fn lock_is_single_instance_and_does_not_replace_existing_state() {
            let root = temp_dir();
            prepare_runtime_directory(&root).unwrap();
            let path = root.join("service.lock");
            let first = acquire_lock(&path).unwrap();
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert!(matches!(
                acquire_lock(&path).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            ));
            drop(first);
            let second = acquire_lock(&path).unwrap();
            drop(second);
            fs::remove_file(path).unwrap();
            fs::remove_dir(root).unwrap();
        }

        #[test]
        fn primary_instance_prevents_second_service_and_cleans_up() {
            let root = temp_dir();
            let paths = RuntimePaths {
                socket: root.join("service.sock"),
                lock: root.join("service.lock"),
                directory: root.clone(),
            };
            let primary = PrimaryInstance::bind(paths.clone()).unwrap();
            assert!(primary.listener().local_addr().is_ok());
            assert!(matches!(
                PrimaryInstance::bind(paths.clone()),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock
            ));
            assert!(paths.socket.exists());
            assert!(paths.lock.exists());
            drop(primary);
            assert!(!paths.socket.exists());
            assert!(!paths.lock.exists());
            fs::remove_dir(root).unwrap();
        }

        #[test]
        fn later_client_attaches_to_the_existing_primary_instance() {
            let root = temp_dir();
            let paths = RuntimePaths {
                socket: root.join("service.sock"),
                lock: root.join("service.lock"),
                directory: root.clone(),
            };
            let primary = PrimaryInstance::bind(paths.clone()).unwrap();
            let endpoint = attach_or_bind(paths.clone()).unwrap();
            let Endpoint::Client(stream) = endpoint else {
                panic!("existing primary should produce a client endpoint");
            };
            assert!(stream.peer_addr().is_ok());
            drop(primary);
            assert!(!paths.socket.exists());
            assert!(!paths.lock.exists());
            fs::remove_dir(root).unwrap();
        }

        #[test]
        fn attach_or_bind_starts_a_primary_when_no_socket_exists() {
            let root = temp_dir();
            let paths = RuntimePaths {
                socket: root.join("service.sock"),
                lock: root.join("service.lock"),
                directory: root.clone(),
            };
            let endpoint = attach_or_bind(paths.clone()).unwrap();
            let Endpoint::Primary(primary) = endpoint else {
                panic!("missing service should produce a primary endpoint");
            };
            assert!(primary.listener().local_addr().is_ok());
            drop(primary);
            assert!(!paths.socket.exists());
            assert!(!paths.lock.exists());
            fs::remove_dir(root).unwrap();
        }

        #[test]
        fn peer_credentials_identify_the_current_user() {
            let root = temp_dir();
            prepare_runtime_directory(&root).unwrap();
            let path = root.join("service.sock");
            let listener: UnixListener = bind_socket(&path).unwrap();
            let client = UnixStream::connect(&path).unwrap();
            let (server, _) = listener.accept().unwrap();
            assert_eq!(peer_uid(&server).unwrap(), unsafe { libc::geteuid() });
            assert!(same_user(&server).unwrap());
            drop(client);
            drop(server);
            drop(listener);
            fs::remove_file(path).unwrap();
            fs::remove_dir(root).unwrap();
        }

        #[test]
        fn authenticated_connection_round_trips_one_frame() {
            let root = temp_dir();
            prepare_runtime_directory(&root).unwrap();
            let path = root.join("service.sock");
            let listener = bind_socket(&path).unwrap();
            let client = std::thread::spawn({
                let path = path.clone();
                move || {
                    let mut stream = connect(&path).unwrap();
                    let hello = crate::wire::encode_frame(&crate::wire::Frame::Hello {
                        version: crate::wire::PROTOCOL_VERSION,
                        role: "client".into(),
                    }).unwrap();
                    send_frame(&mut stream, &hello).unwrap();
                    let mut reader = BufReader::new(stream);
                    let ack = receive_frame(&mut reader).unwrap().unwrap();
                    assert!(matches!(
                        crate::wire::decode_frame(&ack).unwrap(),
                        crate::wire::Frame::HelloAck { version: crate::wire::PROTOCOL_VERSION }
                    ));
                }
            });
            let mut server = accept_authenticated(&listener).unwrap();
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let hello = receive_frame(&mut reader).unwrap().unwrap();
            assert!(matches!(
                crate::wire::decode_frame(&hello).unwrap(),
                crate::wire::Frame::Hello { version: crate::wire::PROTOCOL_VERSION, .. }
            ));
            send_frame(
                &mut server,
                &crate::wire::encode_frame(&crate::wire::Frame::HelloAck {
                    version: crate::wire::PROTOCOL_VERSION,
                }).unwrap(),
            ).unwrap();
            client.join().unwrap();
            drop(listener);
            fs::remove_file(path).unwrap();
            fs::remove_dir(root).unwrap();
        }

        #[test]
        fn frame_writer_rejects_line_injection() {
            let root = temp_dir();
            prepare_runtime_directory(&root).unwrap();
            let path = root.join("service.sock");
            let listener = bind_socket(&path).unwrap();
            let client = UnixStream::connect(&path).unwrap();
            let (mut server, _) = listener.accept().unwrap();
            assert_eq!(
                send_frame(&mut server, "first\nforged").unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
            drop(client);
            drop(listener);
            fs::remove_file(path).unwrap();
            fs::remove_dir(root).unwrap();
        }

        #[test]
        fn socket_pumps_forward_frames_in_both_directions() {
            let root = temp_dir();
            prepare_runtime_directory(&root).unwrap();
            let path = root.join("service.sock");
            let listener = bind_socket(&path).unwrap();
            let client = UnixStream::connect(&path).unwrap();
            let (server, _) = listener.accept().unwrap();
            let (to_socket, outgoing) = mpsc::channel();
            let (incoming, from_socket) = mpsc::channel();
            let (reader, writer) = spawn_socket_pumps(server, outgoing, incoming).unwrap();
            let mut client = client;
            send_frame(&mut client, "from-client").unwrap();
            assert_eq!(from_socket.recv().unwrap(), "from-client");
            to_socket.send("from-service".into()).unwrap();
            let mut client_reader = BufReader::new(client.try_clone().unwrap());
            assert_eq!(
                receive_frame(&mut client_reader).unwrap().as_deref(),
                Some("from-service")
            );
            drop(client_reader);
            drop(to_socket);
            drop(client);
            reader.join().unwrap();
            writer.join().unwrap();
            drop(listener);
            fs::remove_file(path).unwrap();
            fs::remove_dir(root).unwrap();
        }

        #[test]
        fn runtime_paths_use_the_per_user_runtime_directory() {
            let _guard = ENV_LOCK.lock().unwrap();
            let old = std::env::var_os("XDG_RUNTIME_DIR");
            let root = temp_dir();
            // SAFETY: this test serializes access to the process environment.
            unsafe { std::env::set_var("XDG_RUNTIME_DIR", &root); }
            let paths = runtime_paths().unwrap();
            assert_eq!(paths.directory, root.join("monogram"));
            assert_eq!(paths.socket, root.join("monogram/monogram-service.sock"));
            assert_eq!(paths.lock, root.join("monogram/monogram-service.lock"));
            if let Some(old) = old {
                unsafe { std::env::set_var("XDG_RUNTIME_DIR", old); }
            } else {
                unsafe { std::env::remove_var("XDG_RUNTIME_DIR"); }
            }
        }
    }
}
