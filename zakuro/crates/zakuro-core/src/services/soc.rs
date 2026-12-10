//! soc:U / soc:P, BSD-style host socket HLE for Nintendo 3DS titles.
//!
//! Implemented strictly with Rust's standard library (`std::net`, `std::sync`,
//! `std::thread`) so `zakuro-core` stays free of host networking crates and
//! builds cleanly on Linux, Windows, macOS, Android, and Horizon.
//!
//! All OS sockets are kept non-blocking under the hood; blocking 3DS IPC calls
//! (`Poll`, blocking `RecvFrom`/`RecvFromOther`, `Accept`, blocking TCP
//! `Connect`, and `GetHostByName`) park the calling guest thread cooperatively
//! in `ThreadStatus::WaitSync` and complete in [`tick`] without stalling the
//! emulator or audio/GPU loops.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Read, Write};
use std::net::{
    IpAddr, Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream, ToSocketAddrs,
    UdpSocket,
};
use std::sync::mpsc;

use serde::{Deserialize, Serialize};
use zakuro_common::result::errors;
use zakuro_common::VAddr;

use crate::kernel::ipc::{CommandBuffer, Descriptor, Header};
use crate::kernel::object::{KObject, ObjectId};
use crate::kernel::sync::{Event, ResetType};
use crate::kernel::thread::{nanos_to_ticks, ThreadId, ThreadStatus, WaitSyscall};
use crate::System;

// --- 3DS Address Families / Types / Protocols -----------------------------
const CTR_AF_UNSPEC: u32 = 0;
const CTR_AF_INET: u32 = 2;

const CTR_SOCK_STREAM: u32 = 1;
const CTR_SOCK_DGRAM: u32 = 2;

const CTR_IPPROTO_IP: u32 = 0;
const CTR_IPPROTO_TCP: u32 = 6;
const CTR_IPPROTO_UDP: u32 = 17;

// --- 3DS Poll Flags (CTRPollFD) -------------------------------------------
const CTR_POLLRDNORM: u32 = 1 << 0;
const CTR_POLLRDBAND: u32 = 1 << 1;
const CTR_POLLPRI: u32 = 1 << 2;
const CTR_POLLWRNORM: u32 = 1 << 3;
const CTR_POLLWRBAND: u32 = 1 << 4;
const CTR_POLLERR: u32 = 1 << 5;
const CTR_POLLHUP: u32 = 1 << 6;
const CTR_POLLNVAL: u32 = 1 << 7;

// --- 3DS Send/Recv Flags & Shutdown Modes ---------------------------------
const CTR_MSG_PEEK: u32 = 0x2;
const CTR_MSG_DONTWAIT: u32 = 0x4;

const CTR_F_GETFL: u32 = 3;
const CTR_F_SETFL: u32 = 4;
const CTR_O_NONBLOCK: u32 = 4;

const CTR_SHUT_RD: i32 = 0;
const CTR_SHUT_WR: i32 = 1;
const CTR_SHUT_RDWR: i32 = 2;

// --- 3DS Socket Options ---------------------------------------------------
const CTR_SOL_IP: u32 = 0x0000;
const CTR_SOL_TCP: u32 = 0x0006;
const CTR_SOL_CONFIG: u32 = 0xFFFE;
const CTR_SOL_SOCKET: u32 = 0xFFFF;

const CTR_IP_TOS: i32 = 0x0007;
const CTR_IP_TTL: i32 = 0x0008;

const CTR_SO_REUSEADDR: i32 = 0x0004;
const CTR_SO_LINGER: i32 = 0x0080;
const CTR_SO_OOBINLINE: i32 = 0x0100;
const CTR_SO_SNDBUF: i32 = 0x1001;
const CTR_SO_RCVBUF: i32 = 0x1002;
const CTR_SO_BROADCAST: i32 = 0x0020;
const CTR_SO_TYPE: i32 = 0x1008;
const CTR_SO_ERROR: i32 = 0x1009;

const CTR_TCP_NODELAY: i32 = 0x2001;

// --- GetNetworkOpt Options ------------------------------------------------
const NETOPT_MAC_ADDRESS: u32 = 0x1004;
const NETOPT_IP_INFO: u32 = 0x4003;
const NETOPT_IP_MTU: u32 = 0x4004;
const NETOPT_DNS_TABLE: u32 = 0xB003;
const SOC_ERR_INVALID_ENUM_VALUE: i32 = -32731; // 0xFFFF8025

// --- 3DS Negative Errnos --------------------------------------------------
const CTR_EACCES: i32 = -2;
const CTR_EADDRINUSE: i32 = -3;
const CTR_EADDRNOTAVAIL: i32 = -4;
const CTR_EAFNOSUPPORT: i32 = -5;
const CTR_EAGAIN: i32 = -6;
const CTR_EALREADY: i32 = -7;
const CTR_EBADF: i32 = -8;
const CTR_ECONNABORTED: i32 = -13;
const CTR_ECONNREFUSED: i32 = -14;
const CTR_ECONNRESET: i32 = -15;
const CTR_EDESTADDRREQ: i32 = -17;
const CTR_EHOSTUNREACH: i32 = -23;
const CTR_EINPROGRESS: i32 = -26;
const CTR_EINTR: i32 = -27;
const CTR_EINVAL: i32 = -28;
const CTR_EISCONN: i32 = -30;
const CTR_EMSGSIZE: i32 = -35;
const CTR_ENETDOWN: i32 = -38;
const CTR_ENETUNREACH: i32 = -40;
const CTR_ENOBUFS: i32 = -42;
const CTR_ENOPROTOOPT: i32 = -51;
const CTR_ENOTCONN: i32 = -56;
const CTR_EOPNOTSUPP: i32 = -63;
const CTR_EPIPE: i32 = -66;
const CTR_EPROTONOSUPPORT: i32 = -68;
const CTR_EPROTOTYPE: i32 = -69;
const CTR_ETIMEDOUT: i32 = -76;
const CTR_EAI_NONAME: i32 = -305;

const CTR_SOCKADDR_IN_SIZE: usize = 8;
const CTR_POLLFD_SIZE: usize = 12;
const CTR_ADDRINFO_SIZE: usize = 0x130;
const HOSTBYNAME_DATA_SIZE: usize = 0x1A88;
const MAX_HOST_ENTRIES: usize = 24;
const MAX_IO_LEN: usize = 0x10_0000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SocketMeta {
    pub owner_process: u32,
    pub is_global: bool,
    pub blocking: bool,
    pub sock_type: u32,
}

#[derive(Debug, Clone, Copy)]
struct SocketOpts {
    ttl: Option<u32>,
    nodelay: bool,
    reuse_addr: bool,
    broadcast: bool,
    sndbuf: u32,
    rcvbuf: u32,
    oob_inline: bool,
    linger: (u32, u32),
    tos: u32,
}

impl Default for SocketOpts {
    fn default() -> Self {
        Self {
            ttl: None,
            nodelay: false,
            reuse_addr: false,
            broadcast: false,
            sndbuf: 65_536,
            rcvbuf: 65_536,
            oob_inline: false,
            linger: (0, 0),
            tos: 0,
        }
    }
}

enum SocketKind {
    UnboundUdp,
    Udp {
        socket: UdpSocket,
        connected_peer: Option<SocketAddrV4>,
    },
    UnboundTcp {
        bound_addr: Option<SocketAddrV4>,
    },
    TcpConnecting {
        rx: mpsc::Receiver<Result<TcpStream, i32>>,
        peer: SocketAddrV4,
    },
    Tcp {
        stream: TcpStream,
    },
    TcpListener {
        listener: TcpListener,
        pending_accept: VecDeque<(TcpStream, SocketAddr)>,
    },
    TcpError(i32),
}

struct SocketRuntime {
    kind: SocketKind,
    opts: SocketOpts,
    last_error: i32,
    shutdown_rd: bool,
    shutdown_wr: bool,
}

impl SocketRuntime {
    fn new(kind: SocketKind) -> Self {
        Self {
            kind,
            opts: SocketOpts::default(),
            last_error: 0,
            shutdown_rd: false,
            shutdown_wr: false,
        }
    }

    fn apply_opts(&self) {
        match &self.kind {
            SocketKind::Udp { socket, .. } => {
                if let Some(ttl) = self.opts.ttl {
                    let _ = socket.set_ttl(ttl);
                }
                let _ = socket.set_broadcast(self.opts.broadcast);
            }
            SocketKind::Tcp { stream } => {
                if let Some(ttl) = self.opts.ttl {
                    let _ = stream.set_ttl(ttl);
                }
                let _ = stream.set_nodelay(self.opts.nodelay);
            }
            SocketKind::TcpListener { listener, .. } => {
                if let Some(ttl) = self.opts.ttl {
                    let _ = listener.set_ttl(ttl);
                }
            }
            SocketKind::UnboundUdp
            | SocketKind::UnboundTcp { .. }
            | SocketKind::TcpConnecting { .. }
            | SocketKind::TcpError(_) => {}
        }
    }

    /// Drives an in-progress background TCP connect if it has settled.
    fn advance_connect(&mut self) {
        let SocketKind::TcpConnecting { rx, .. } = &self.kind else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(stream)) => {
                let _ = stream.set_nonblocking(true);
                self.kind = SocketKind::Tcp { stream };
                self.last_error = 0;
                self.apply_opts();
            }
            Ok(Err(neg_err)) => {
                self.kind = SocketKind::TcpError(neg_err);
                self.last_error = (-neg_err).max(1);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.kind = SocketKind::TcpError(CTR_ECONNABORTED);
                self.last_error = (-CTR_ECONNABORTED).max(1);
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct InterfaceInfo {
    address: [u8; 4],
    netmask: [u8; 4],
    broadcast: [u8; 4],
}

#[derive(Debug, Clone)]
struct PollEntry {
    fd: u32,
    events: u32,
    revents: u32,
    libctru_wr_bug: bool,
}

enum PendingOpKind {
    Poll {
        entries: Vec<PollEntry>,
        deadline_tick: Option<u64>,
    },
    RecvFrom {
        fd: u32,
        len: u32,
        flags: u32,
        addr_len: u32,
        other_buf: Option<(u32, u32)>, // Some((mapped_desc, out_ptr)) for RecvFromOther
    },
    Accept {
        fd: u32,
        max_addr_len: u32,
        pid: u32,
    },
    Connect {
        fd: u32,
    },
    GetHostByName {
        name: String,
        out_buf_len: u32,
        rx: mpsc::Receiver<Vec<[u8; 4]>>,
    },
    GetAddrInfo {
        port: u16,
        socktype: u32,
        protocol: u32,
        flags: u32,
        out_size: u32,
        rx: mpsc::Receiver<Result<Vec<[u8; 4]>, i32>>,
    },
}

struct PendingSocOp {
    thread: ThreadId,
    tls: VAddr,
    event: ObjectId,
    kind: PendingOpKind,
}

impl PendingOpKind {
    fn references_fd(&self, target_fd: u32) -> bool {
        match self {
            PendingOpKind::Poll { entries, .. } => entries.iter().any(|e| e.fd == target_fd),
            PendingOpKind::RecvFrom { fd, .. }
            | PendingOpKind::Accept { fd, .. }
            | PendingOpKind::Connect { fd } => *fd == target_fd,
            PendingOpKind::GetHostByName { .. } | PendingOpKind::GetAddrInfo { .. } => false,
        }
    }
}

#[derive(Default)]
struct SocRuntime {
    sockets: BTreeMap<u32, SocketRuntime>,
    pending_ops: Vec<PendingSocOp>,
    cached_interface: Option<InterfaceInfo>,
}

/// Persisted + runtime state for `soc:U` / `soc:P`.
#[derive(Serialize, Deserialize)]
pub struct SocState {
    pub initialized_processes: BTreeSet<u32>,
    next_fd: u32,
    sockets_meta: BTreeMap<u32, SocketMeta>,
    /// Optional hostname -> IPv4 overrides resolved before host DNS (useful for tests/custom servers).
    pub dns_overrides: BTreeMap<String, [u8; 4]>,
    #[serde(skip)]
    runtime: SocRuntime,
}

impl Default for SocState {
    fn default() -> Self {
        Self {
            initialized_processes: BTreeSet::new(),
            next_fd: 1,
            sockets_meta: BTreeMap::new(),
            dns_overrides: BTreeMap::new(),
            runtime: SocRuntime::default(),
        }
    }
}

impl SocState {
    pub fn has_pending_ops(&self) -> bool {
        !self.runtime.pending_ops.is_empty()
    }
}

/// Drops any runtime-only pending socket ops after loading a savestate and
/// wakes any restored threads that were cooperatively blocked on a `soc:U`
/// syscall with a clean error reply so they never stall indefinitely.
pub fn end_after_load(system: &mut System) {
    let pending = std::mem::take(&mut system.services.soc.runtime.pending_ops);
    for op in pending {
        system.kernel.objects.release(op.event);
    }
    system.services.soc.runtime.sockets.clear();

    let stuck: Vec<(ThreadId, VAddr, Vec<ObjectId>)> = system
        .kernel
        .threads
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            t.status == ThreadStatus::WaitSync
                && t.wait_syscall == Some(WaitSyscall::SendSyncRequest)
        })
        .map(|(id, t)| (id as ThreadId, t.tls, t.wait_objects.clone()))
        .collect();

    for (_tid, tls, events) in stuck {
        let buf = CommandBuffer::new(tls);
        let cmd = buf.header(&mut system.memory).command_id();
        match cmd {
            0x0004 => finish_accept(system, &buf, tls, Err(CTR_ECONNRESET), 8),
            0x0006 => buf.reply(&mut system.memory, 0x0006, &[CTR_ECONNRESET as u32]),
            0x0007 => {
                let mapped_desc = buf.get(&mut system.memory, 7);
                let out_ptr = buf.get(&mut system.memory, 8);
                finish_recvfrom_other(
                    system,
                    &buf,
                    tls,
                    Err(CTR_ECONNRESET),
                    8,
                    mapped_desc,
                    out_ptr,
                );
            }
            0x0008 => finish_recvfrom(system, &buf, tls, Err(CTR_ECONNRESET), 0, 8),
            0x000D => finish_gethostbyname(system, &buf, tls, "", &[], 0),
            0x000F => finish_getaddrinfo(system, &buf, tls, Err(CTR_EAI_NONAME), 0, 0, 0, 0, 0),
            0x0014 => write_static_reply_with_words(
                system,
                &buf,
                0x0014,
                tls,
                &[CTR_ECONNRESET as u32],
                Some((0, &[])),
                None,
            ),
            other => buf.reply(&mut system.memory, other, &[CTR_ECONNRESET as u32]),
        }
        for ev in events {
            system.kernel.signal_event(ev);
        }
    }
}

/// Drives any cooperatively blocked `soc:U` requests.
pub fn tick(system: &mut System) {
    if system.services.soc.runtime.pending_ops.is_empty() {
        return;
    }

    let pending = std::mem::take(&mut system.services.soc.runtime.pending_ops);
    let mut remaining = Vec::new();
    let now_tick = system.cpu.cycles;

    for op in pending {
        if !thread_waiting_on(system, op.thread, op.event) {
            system.kernel.objects.release(op.event);
            continue;
        }
        match try_complete_pending(system, op, now_tick) {
            Ok(()) => {}
            Err(still_pending) => remaining.push(still_pending),
        }
    }
    system.services.soc.runtime.pending_ops.extend(remaining);
}

fn thread_waiting_on(system: &System, thread_id: ThreadId, event: ObjectId) -> bool {
    system
        .kernel
        .threads
        .get(thread_id as usize)
        .is_some_and(|t| t.status == ThreadStatus::WaitSync && t.wait_objects.contains(&event))
}

fn park_current_thread(system: &mut System, kind: PendingOpKind) {
    let Some(thread_id) = system.kernel.current_thread else {
        return;
    };
    let tls = system.kernel.thread(thread_id).tls;
    let event = system
        .kernel
        .objects
        .insert(KObject::Event(Event::new(ResetType::OneShot, "soc:op")));
    system.kernel.objects.add_ref(event);
    let tick = system.cpu.cycles;
    system.kernel.begin_wait(vec![event], false, None, tick);
    system.kernel.thread_mut(thread_id).wait_syscall = Some(WaitSyscall::SendSyncRequest);
    system.services.soc.runtime.pending_ops.push(PendingSocOp {
        thread: thread_id,
        tls,
        event,
        kind,
    });
}

fn complete_pending_op(system: &mut System, event: ObjectId) {
    system.kernel.signal_event(event);
    system.kernel.objects.release(event);
}

fn try_complete_pending(
    system: &mut System,
    mut op: PendingSocOp,
    now_tick: u64,
) -> Result<(), PendingSocOp> {
    let buffer = CommandBuffer::new(op.tls);
    match &mut op.kind {
        PendingOpKind::Poll {
            entries,
            deadline_tick,
        } => {
            let ready = evaluate_poll(&mut system.services.soc, entries);
            let timed_out = deadline_tick.is_some_and(|deadline| now_tick >= deadline);
            if ready > 0 || timed_out {
                let raw = encode_pollfds(entries);
                write_static_reply_with_words(
                    system,
                    &buffer,
                    0x0014,
                    op.tls,
                    &[ready as u32],
                    Some((0, &raw)),
                    None,
                );
                complete_pending_op(system, op.event);
                Ok(())
            } else {
                Err(op)
            }
        }
        PendingOpKind::RecvFrom {
            fd,
            len,
            flags,
            addr_len,
            other_buf,
        } => {
            match try_recv_from_impl(&mut system.services.soc, *fd, *len as usize, *flags) {
                Err(CTR_EAGAIN) => Err(op),
                outcome => {
                    match other_buf {
                        Some((mapped_desc, out_ptr)) => {
                            finish_recvfrom_other(
                                system,
                                &buffer,
                                op.tls,
                                outcome,
                                *addr_len as usize,
                                *mapped_desc,
                                *out_ptr,
                            );
                        }
                        None => {
                            finish_recvfrom(
                                system,
                                &buffer,
                                op.tls,
                                outcome,
                                *len as usize,
                                *addr_len as usize,
                            );
                        }
                    }
                    complete_pending_op(system, op.event);
                    Ok(())
                }
            }
        }
        PendingOpKind::Accept {
            fd,
            max_addr_len,
            pid,
        } => {
            match try_accept_impl(&mut system.services.soc, *fd, *pid) {
                Err(CTR_EAGAIN) => Err(op),
                outcome => {
                    finish_accept(system, &buffer, op.tls, outcome, *max_addr_len as usize);
                    complete_pending_op(system, op.event);
                    Ok(())
                }
            }
        }
        PendingOpKind::Connect { fd } => {
            if let Some(rt) = system.services.soc.runtime.sockets.get_mut(fd) {
                rt.advance_connect();
                match rt.kind {
                    SocketKind::TcpConnecting { .. } => Err(op),
                    SocketKind::Tcp { .. } => {
                        buffer.reply(&mut system.memory, 0x0006, &[0]);
                        complete_pending_op(system, op.event);
                        Ok(())
                    }
                    SocketKind::TcpError(err) => {
                        buffer.reply(&mut system.memory, 0x0006, &[err as u32]);
                        complete_pending_op(system, op.event);
                        Ok(())
                    }
                    _ => {
                        buffer.reply(&mut system.memory, 0x0006, &[CTR_EINVAL as u32]);
                        complete_pending_op(system, op.event);
                        Ok(())
                    }
                }
            } else {
                buffer.reply(&mut system.memory, 0x0006, &[CTR_EBADF as u32]);
                complete_pending_op(system, op.event);
                Ok(())
            }
        }
        PendingOpKind::GetHostByName {
            name,
            out_buf_len,
            rx,
        } => match rx.try_recv() {
            Ok(ips) => {
                finish_gethostbyname(system, &buffer, op.tls, name, &ips, *out_buf_len as usize);
                complete_pending_op(system, op.event);
                Ok(())
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                finish_gethostbyname(system, &buffer, op.tls, name, &[], *out_buf_len as usize);
                complete_pending_op(system, op.event);
                Ok(())
            }
            Err(mpsc::TryRecvError::Empty) => Err(op),
        },
        PendingOpKind::GetAddrInfo {
            port,
            socktype,
            protocol,
            flags,
            out_size,
            rx,
        } => match rx.try_recv() {
            Ok(res) => {
                finish_getaddrinfo(
                    system,
                    &buffer,
                    op.tls,
                    res,
                    *port,
                    *socktype,
                    *protocol,
                    *flags,
                    *out_size as usize,
                );
                complete_pending_op(system, op.event);
                Ok(())
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                finish_getaddrinfo(
                    system,
                    &buffer,
                    op.tls,
                    Err(CTR_EAI_NONAME),
                    *port,
                    *socktype,
                    *protocol,
                    *flags,
                    *out_size as usize,
                );
                complete_pending_op(system, op.event);
                Ok(())
            }
            Err(mpsc::TryRecvError::Empty) => Err(op),
        },
    }
}

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    let command = header.command_id();
    let pid = system.kernel.process_id;
    let tls = system.kernel.current().map_or(0, |t| t.tls);

    match command {
        // InitializeSockets(mem_size, ProcessId, CopyHandle(shmem))
        0x0001 => {
            if !system.services.soc.initialized_processes.insert(pid) {
                buffer.reply_error(
                    &mut system.memory,
                    command,
                    errors::SOC_ALREADY_INITIALIZED.0,
                );
            } else {
                buffer.reply(&mut system.memory, command, &[]);
            }
            true
        }
        // Socket(domain, type, protocol, ProcessId)
        0x0002 => {
            if !check_initialized(system, buffer, command, pid) {
                return true;
            }
            let domain = buffer.get(&mut system.memory, 1);
            let sock_type = buffer.get(&mut system.memory, 2);
            let protocol = buffer.get(&mut system.memory, 3);
            if domain != CTR_AF_INET {
                buffer.reply(&mut system.memory, command, &[CTR_EAFNOSUPPORT as u32]);
                return true;
            }
            let kind = match (sock_type, protocol) {
                (CTR_SOCK_STREAM, CTR_IPPROTO_IP | CTR_IPPROTO_TCP) => SocketKind::UnboundTcp {
                    bound_addr: None,
                },
                (CTR_SOCK_DGRAM, CTR_IPPROTO_IP | CTR_IPPROTO_UDP) => SocketKind::UnboundUdp,
                (CTR_SOCK_STREAM | CTR_SOCK_DGRAM, _) => {
                    buffer.reply(&mut system.memory, command, &[CTR_EPROTONOSUPPORT as u32]);
                    return true;
                }
                _ => {
                    buffer.reply(&mut system.memory, command, &[CTR_EPROTOTYPE as u32]);
                    return true;
                }
            };
            let fd = alloc_fd(&mut system.services.soc);
            system.services.soc.sockets_meta.insert(
                fd,
                SocketMeta {
                    owner_process: pid,
                    is_global: false,
                    blocking: true,
                    sock_type,
                },
            );
            system
                .services
                .soc
                .runtime
                .sockets
                .insert(fd, SocketRuntime::new(kind));
            buffer.reply(&mut system.memory, command, &[fd]);
            true
        }
        // Listen(fd, backlog, ProcessId)
        0x0003 => {
            let fd = buffer.get(&mut system.memory, 1);
            let _backlog = buffer.get(&mut system.memory, 2);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let ret = listen_impl(&mut system.services.soc, fd);
            buffer.reply(&mut system.memory, command, &[ret as u32]);
            true
        }
        // Accept(fd, max_addr_len, ProcessId)
        0x0004 => {
            let fd = buffer.get(&mut system.memory, 1);
            let max_addr_len = buffer.get(&mut system.memory, 2);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let blocking = is_blocking(&system.services.soc, fd);
            match try_accept_impl(&mut system.services.soc, fd, pid) {
                Err(CTR_EAGAIN) if blocking => {
                    park_current_thread(
                        system,
                        PendingOpKind::Accept {
                            fd,
                            max_addr_len,
                            pid,
                        },
                    );
                }
                outcome => {
                    finish_accept(system, buffer, tls, outcome, max_addr_len as usize);
                }
            }
            true
        }
        // Bind(fd, addr_len, ProcessId, StaticBuffer(addr))
        0x0005 => {
            let fd = buffer.get(&mut system.memory, 1);
            let addr_len = buffer.get(&mut system.memory, 2) as usize;
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let addr_bytes = read_input_static(system, buffer, 5, addr_len);
            let ret = match decode_sockaddr(&addr_bytes) {
                Ok(addr) => bind_impl(&mut system.services.soc, fd, addr),
                Err(err) => err,
            };
            buffer.reply(&mut system.memory, command, &[ret as u32]);
            true
        }
        // Connect(fd, addr_len, ProcessId, StaticBuffer(addr))
        0x0006 => {
            let fd = buffer.get(&mut system.memory, 1);
            let addr_len = buffer.get(&mut system.memory, 2) as usize;
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let addr_bytes = read_input_static(system, buffer, 5, addr_len);
            let blocking = is_blocking(&system.services.soc, fd);
            let ret = match decode_sockaddr(&addr_bytes) {
                Ok(addr) => start_connect_impl(&mut system.services.soc, fd, addr, blocking),
                Err(err) => Ok(err),
            };
            match ret {
                Ok(code) => buffer.reply(&mut system.memory, command, &[code as u32]),
                Err(()) => park_current_thread(system, PendingOpKind::Connect { fd }),
            }
            true
        }
        // RecvFromOther(fd, len, flags, addr_len, ProcessId, MappedBuffer(out_buf))
        0x0007 => {
            let fd = buffer.get(&mut system.memory, 1);
            let len = buffer.get(&mut system.memory, 2);
            let flags = buffer.get(&mut system.memory, 3);
            let addr_len = buffer.get(&mut system.memory, 4);
            let mapped_desc = buffer.get(&mut system.memory, 7);
            let out_ptr = buffer.get(&mut system.memory, 8);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let cap_len = match Descriptor::parse(mapped_desc) {
                Descriptor::MappedBuffer { size, .. } => len.min(size),
                _ => len,
            }
            .min(MAX_IO_LEN as u32);
            let dont_wait = !is_blocking(&system.services.soc, fd) || (flags & CTR_MSG_DONTWAIT) != 0;
            match try_recv_from_impl(&mut system.services.soc, fd, cap_len as usize, flags) {
                Err(CTR_EAGAIN) if !dont_wait => {
                    park_current_thread(
                        system,
                        PendingOpKind::RecvFrom {
                            fd,
                            len: cap_len,
                            flags,
                            addr_len,
                            other_buf: Some((mapped_desc, out_ptr)),
                        },
                    );
                }
                outcome => {
                    finish_recvfrom_other(
                        system,
                        buffer,
                        tls,
                        outcome,
                        addr_len as usize,
                        mapped_desc,
                        out_ptr,
                    );
                }
            }
            true
        }
        // RecvFrom(fd, len, flags, addr_len, ProcessId)
        0x0008 => {
            let fd = buffer.get(&mut system.memory, 1);
            let len = buffer.get(&mut system.memory, 2).min(MAX_IO_LEN as u32);
            let flags = buffer.get(&mut system.memory, 3);
            let addr_len = buffer.get(&mut system.memory, 4);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let dont_wait = !is_blocking(&system.services.soc, fd) || (flags & CTR_MSG_DONTWAIT) != 0;
            match try_recv_from_impl(&mut system.services.soc, fd, len as usize, flags) {
                Err(CTR_EAGAIN) if !dont_wait => {
                    park_current_thread(
                        system,
                        PendingOpKind::RecvFrom {
                            fd,
                            len,
                            flags,
                            addr_len,
                            other_buf: None,
                        },
                    );
                }
                outcome => {
                    finish_recvfrom(
                        system,
                        buffer,
                        tls,
                        outcome,
                        len as usize,
                        addr_len as usize,
                    );
                }
            }
            true
        }
        // SendToOther(fd, len, flags, addr_len, ProcessId, StaticBuffer(addr), MappedBuffer(in_buf))
        0x0009 => {
            let fd = buffer.get(&mut system.memory, 1);
            let len = (buffer.get(&mut system.memory, 2) as usize).min(MAX_IO_LEN);
            let flags = buffer.get(&mut system.memory, 3);
            let addr_len = buffer.get(&mut system.memory, 4) as usize;
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let addr_bytes = read_input_static(system, buffer, 7, addr_len);
            let mapped_desc = buffer.get(&mut system.memory, 9);
            let in_ptr = buffer.get(&mut system.memory, 10);
            let read_len = match Descriptor::parse(mapped_desc) {
                Descriptor::MappedBuffer { size, .. } => len.min(size as usize),
                _ => len,
            };
            let mut data = vec![0u8; read_len];
            if !data.is_empty() && in_ptr != 0 {
                system.memory.read_bytes(in_ptr, &mut data);
            }
            let ret = send_to_impl(
                &mut system.services.soc,
                fd,
                &data,
                flags,
                (addr_len > 0).then_some(addr_bytes.as_slice()),
            );
            buffer.set(&mut system.memory, 0, Header::new(command, 2, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, ret as u32);
            buffer.set(&mut system.memory, 3, mapped_desc);
            buffer.set(&mut system.memory, 4, in_ptr);
            true
        }
        // SendToSingle(fd, len, flags, addr_len, ProcessId, StaticBuffer(in_buf), StaticBuffer(addr))
        0x000A => {
            let fd = buffer.get(&mut system.memory, 1);
            let len = (buffer.get(&mut system.memory, 2) as usize).min(MAX_IO_LEN);
            let flags = buffer.get(&mut system.memory, 3);
            let addr_len = buffer.get(&mut system.memory, 4) as usize;
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let data = read_input_static(system, buffer, 7, len);
            let addr_bytes = read_input_static(system, buffer, 9, addr_len);
            let ret = send_to_impl(
                &mut system.services.soc,
                fd,
                &data,
                flags,
                (addr_len > 0).then_some(addr_bytes.as_slice()),
            );
            buffer.reply(&mut system.memory, command, &[ret as u32]);
            true
        }
        // Close(fd, ProcessId)
        0x000B => {
            let fd = buffer.get(&mut system.memory, 1);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            close_fd_and_wake(system, fd);
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }
        // Shutdown(fd, how, ProcessId)
        0x000C => {
            let fd = buffer.get(&mut system.memory, 1);
            let how = buffer.get(&mut system.memory, 2) as i32;
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let ret = shutdown_impl(system, fd, how);
            buffer.reply(&mut system.memory, command, &[ret as u32]);
            true
        }
        // GetHostByName(name_len, out_buf_len, StaticBuffer(name))
        0x000D => {
            let name_len = (buffer.get(&mut system.memory, 1) as usize).min(256);
            let out_buf_len = buffer.get(&mut system.memory, 2);
            let raw_name = read_input_static(system, buffer, 3, name_len);
            let name = c_str_from_bytes(&raw_name);
            if let Some(ips) = try_resolve_fast(&system.services.soc, &name) {
                finish_gethostbyname(system, buffer, tls, &name, &ips, out_buf_len as usize);
            } else if name.is_empty() {
                finish_gethostbyname(system, buffer, tls, &name, &[], out_buf_len as usize);
            } else {
                let (tx, rx) = mpsc::channel();
                let query = name.clone();
                std::thread::spawn(move || {
                    let ips = resolve_ipv4_host(&query);
                    let _ = tx.send(ips);
                });
                park_current_thread(
                    system,
                    PendingOpKind::GetHostByName {
                        name,
                        out_buf_len,
                        rx,
                    },
                );
            }
            true
        }
        // GetHostByAddr(addr_len, type, out_buf_len, StaticBuffer(addr))
        0x000E => {
            let addr_len = (buffer.get(&mut system.memory, 1) as usize).min(64);
            let _af_type = buffer.get(&mut system.memory, 2);
            let out_buf_len = buffer.get(&mut system.memory, 3) as usize;
            let raw = read_input_static(system, buffer, 4, addr_len);
            let ip = extract_ipv4(&raw);
            match ip {
                Some(ip) => {
                    let name = if ip == [127, 0, 0, 1] {
                        "localhost".to_owned()
                    } else {
                        Ipv4Addr::from(ip).to_string()
                    };
                    finish_gethostbyname(system, buffer, tls, &name, &[ip], out_buf_len);
                }
                None => {
                    write_static_reply_with_words(
                        system,
                        buffer,
                        command,
                        tls,
                        &[CTR_EAI_NONAME as u32],
                        Some((0, &[])),
                        None,
                    );
                }
            }
            true
        }
        // GetAddrInfo(node_len, service_len, hints_size, out_size, StaticBuffer(node), StaticBuffer(service), StaticBuffer(hints))
        0x000F => {
            let node_len = (buffer.get(&mut system.memory, 1) as usize).min(256);
            let service_len = (buffer.get(&mut system.memory, 2) as usize).min(64);
            let hints_size = buffer.get(&mut system.memory, 3) as usize;
            let out_size = buffer.get(&mut system.memory, 4);
            let node_raw = read_input_static(system, buffer, 5, node_len);
            let svc_raw = read_input_static(system, buffer, 7, service_len);
            let hints_raw = read_input_static(system, buffer, 9, hints_size.min(CTR_ADDRINFO_SIZE));

            let (flags, family, socktype, protocol) = parse_addrinfo_hints(&hints_raw);
            if family != CTR_AF_UNSPEC && family != CTR_AF_INET {
                write_static_reply_with_words(
                    system,
                    buffer,
                    command,
                    tls,
                    &[(-303i32) as u32, 0],
                    Some((0, &[])),
                    None,
                );
                return true;
            }
            let (socktype, protocol) = match (socktype, protocol) {
                (0, CTR_IPPROTO_TCP) => (CTR_SOCK_STREAM, CTR_IPPROTO_TCP),
                (0, CTR_IPPROTO_UDP) => (CTR_SOCK_DGRAM, CTR_IPPROTO_UDP),
                (CTR_SOCK_STREAM, 0) => (CTR_SOCK_STREAM, CTR_IPPROTO_TCP),
                (CTR_SOCK_DGRAM, 0) => (CTR_SOCK_DGRAM, CTR_IPPROTO_UDP),
                pair => pair,
            };

            let svc_str = c_str_from_bytes(&svc_raw);
            let port = svc_str.parse::<u16>().unwrap_or(0);
            let node_str = c_str_from_bytes(&node_raw);

            if node_str.is_empty() {
                let ip = if (flags & 1) != 0 {
                    [0, 0, 0, 0]
                } else {
                    [127, 0, 0, 1]
                };
                finish_getaddrinfo(
                    system,
                    buffer,
                    tls,
                    Ok(vec![ip]),
                    port,
                    socktype,
                    protocol,
                    flags,
                    out_size as usize,
                );
            } else if let Some(ips) = try_resolve_fast(&system.services.soc, &node_str) {
                finish_getaddrinfo(
                    system,
                    buffer,
                    tls,
                    Ok(ips),
                    port,
                    socktype,
                    protocol,
                    flags,
                    out_size as usize,
                );
            } else if (flags & 4) != 0 {
                // AI_NUMERICHOST
                finish_getaddrinfo(
                    system,
                    buffer,
                    tls,
                    Err(CTR_EAI_NONAME),
                    port,
                    socktype,
                    protocol,
                    flags,
                    out_size as usize,
                );
            } else {
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || {
                    let ips = resolve_ipv4_host(&node_str);
                    if ips.is_empty() {
                        let _ = tx.send(Err(CTR_EAI_NONAME));
                    } else {
                        let _ = tx.send(Ok(ips));
                    }
                });
                park_current_thread(
                    system,
                    PendingOpKind::GetAddrInfo {
                        port,
                        socktype,
                        protocol,
                        flags,
                        out_size,
                        rx,
                    },
                );
            }
            true
        }
        // GetNameInfo(socklen, hostlen, servlen, flags, StaticBuffer(sa))
        0x0010 => {
            let socklen = buffer.get(&mut system.memory, 1) as usize;
            let hostlen = (buffer.get(&mut system.memory, 2) as usize).min(256);
            let servlen = (buffer.get(&mut system.memory, 3) as usize).min(64);
            let _flags = buffer.get(&mut system.memory, 4);
            let sa_bytes = read_input_static(system, buffer, 5, socklen);
            match decode_sockaddr(&sa_bytes) {
                Ok(addr) => {
                    let host_str = format!("{}\0", addr.ip());
                    let serv_str = format!("{}\0", addr.port());
                    let host_bytes = host_str.as_bytes();
                    let serv_bytes = serv_str.as_bytes();
                    let mut out_host = vec![0u8; hostlen];
                    let hcopy = host_bytes.len().min(hostlen);
                    out_host[..hcopy].copy_from_slice(&host_bytes[..hcopy]);
                    let mut out_serv = vec![0u8; servlen];
                    let scopy = serv_bytes.len().min(servlen);
                    out_serv[..scopy].copy_from_slice(&serv_bytes[..scopy]);
                    write_static_reply_with_words(
                        system,
                        buffer,
                        command,
                        tls,
                        &[0],
                        Some((0, &out_host)),
                        Some((1, &out_serv)),
                    );
                }
                Err(_) => {
                    write_static_reply_with_words(
                        system,
                        buffer,
                        command,
                        tls,
                        &[(-303i32) as u32],
                        Some((0, &[])),
                        Some((1, &[])),
                    );
                }
            }
            true
        }
        // GetSockOpt(fd, level, optname, optlen, ProcessId)
        0x0011 => {
            let fd = buffer.get(&mut system.memory, 1);
            let level = buffer.get(&mut system.memory, 2);
            let optname = buffer.get(&mut system.memory, 3) as i32;
            let optlen = (buffer.get(&mut system.memory, 4) as usize).min(64);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let (err, data) = getsockopt_impl(&mut system.services.soc, fd, level, optname, optlen);
            let reported_len = data.len() as u32;
            write_static_reply_with_words(
                system,
                buffer,
                command,
                tls,
                &[err as u32, reported_len],
                Some((0, &data)),
                None,
            );
            true
        }
        // SetSockOpt(fd, level, optname, optlen, ProcessId, StaticBuffer(optval))
        0x0012 => {
            let fd = buffer.get(&mut system.memory, 1);
            let level = buffer.get(&mut system.memory, 2);
            let optname = buffer.get(&mut system.memory, 3) as i32;
            let optlen = (buffer.get(&mut system.memory, 4) as usize).min(64);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let optval = read_input_static(system, buffer, 7, optlen);
            let ret = setsockopt_impl(&mut system.services.soc, fd, level, optname, &optval);
            buffer.reply(&mut system.memory, command, &[ret as u32]);
            true
        }
        // Fcntl(fd, cmd, arg, ProcessId)
        0x0013 => {
            let fd = buffer.get(&mut system.memory, 1);
            let cmd = buffer.get(&mut system.memory, 2);
            let arg = buffer.get(&mut system.memory, 3);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            let ret = match cmd {
                CTR_F_GETFL => {
                    if is_blocking(&system.services.soc, fd) {
                        0
                    } else {
                        CTR_O_NONBLOCK as i32
                    }
                }
                CTR_F_SETFL => {
                    if let Some(meta) = system.services.soc.sockets_meta.get_mut(&fd) {
                        meta.blocking = (arg & CTR_O_NONBLOCK) == 0;
                    }
                    0
                }
                _ => CTR_EINVAL,
            };
            buffer.reply(&mut system.memory, command, &[ret as u32]);
            true
        }
        // Poll(nfds, timeout_ms, ProcessId, StaticBuffer(fds_in))
        0x0014 => {
            if !check_initialized(system, buffer, command, pid) {
                return true;
            }
            let nfds = (buffer.get(&mut system.memory, 1) as usize).min(256);
            let timeout_ms = buffer.get(&mut system.memory, 2) as i32;
            let raw_in = read_input_static(system, buffer, 5, nfds * CTR_POLLFD_SIZE);
            let mut entries = match decode_pollfds(&raw_in, nfds) {
                Ok(v) => v,
                Err(_) => {
                    write_static_reply_with_words(
                        system,
                        buffer,
                        command,
                        tls,
                        &[CTR_EINVAL as u32],
                        Some((0, &[])),
                        None,
                    );
                    return true;
                }
            };
            for entry in &entries {
                if !validate_fd(system, buffer, command, pid, entry.fd) {
                    return true;
                }
            }
            let ready = evaluate_poll(&mut system.services.soc, &mut entries);
            if ready > 0 || timeout_ms == 0 {
                let raw = encode_pollfds(&entries);
                write_static_reply_with_words(
                    system,
                    buffer,
                    command,
                    tls,
                    &[ready as u32],
                    Some((0, &raw)),
                    None,
                );
            } else {
                let deadline_tick = (timeout_ms > 0).then(|| {
                    system
                        .cpu
                        .cycles
                        .saturating_add(nanos_to_ticks(timeout_ms as u64 * 1_000_000))
                });
                park_current_thread(
                    system,
                    PendingOpKind::Poll {
                        entries,
                        deadline_tick,
                    },
                );
            }
            true
        }
        // SockAtMark(fd, ProcessId)
        0x0015 => {
            let fd = buffer.get(&mut system.memory, 1);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }
        // GetHostId()
        0x0016 => {
            let info = get_default_interface_info(&mut system.services.soc);
            let host_id = u32::from_le_bytes(info.address);
            buffer.reply(&mut system.memory, command, &[host_id]);
            true
        }
        // GetSockName(fd, max_addr_len, ProcessId)
        0x0017 => {
            let fd = buffer.get(&mut system.memory, 1);
            let max_addr_len = buffer.get(&mut system.memory, 2) as usize;
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            match getsockname_impl(&mut system.services.soc, fd) {
                Ok(addr) => {
                    let encoded = encode_sockaddr(addr);
                    let len = encoded.len().min(max_addr_len);
                    write_static_reply_with_words(
                        system,
                        buffer,
                        command,
                        tls,
                        &[0],
                        Some((0, &encoded[..len])),
                        None,
                    );
                }
                Err(err) => {
                    let zeros = vec![0u8; CTR_SOCKADDR_IN_SIZE.min(max_addr_len)];
                    write_static_reply_with_words(
                        system,
                        buffer,
                        command,
                        tls,
                        &[err as u32],
                        Some((0, &zeros)),
                        None,
                    );
                }
            }
            true
        }
        // GetPeerName(fd, max_addr_len, ProcessId)
        0x0018 => {
            let fd = buffer.get(&mut system.memory, 1);
            let max_addr_len = buffer.get(&mut system.memory, 2) as usize;
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            match getpeername_impl(&mut system.services.soc, fd) {
                Ok(addr) => {
                    let encoded = encode_sockaddr(addr);
                    let len = encoded.len().min(max_addr_len);
                    write_static_reply_with_words(
                        system,
                        buffer,
                        command,
                        tls,
                        &[0],
                        Some((0, &encoded[..len])),
                        None,
                    );
                }
                Err(err) => {
                    let zeros = vec![0u8; CTR_SOCKADDR_IN_SIZE.min(max_addr_len)];
                    write_static_reply_with_words(
                        system,
                        buffer,
                        command,
                        tls,
                        &[err as u32],
                        Some((0, &zeros)),
                        None,
                    );
                }
            }
            true
        }
        // ShutdownSockets()
        0x0019 => {
            if !check_initialized(system, buffer, command, pid) {
                return true;
            }
            close_process_sockets(system, pid);
            system.services.soc.initialized_processes.remove(&pid);
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // GetNetworkOpt(level, optname, optlen)
        0x001A => {
            let level = buffer.get(&mut system.memory, 1);
            let optname = buffer.get(&mut system.memory, 2);
            let optlen = (buffer.get(&mut system.memory, 3) as usize).min(4096);
            let (err, out) = get_network_opt_impl(system, level, optname, optlen);
            let reported_len = if err == 0 { out.len() as u32 } else { 0 };
            write_static_reply_with_words(
                system,
                buffer,
                command,
                tls,
                &[err as u32, reported_len],
                Some((0, &out)),
                None,
            );
            true
        }
        // SendToMultiple(fd, len, flags, addr_len, total_addr_len, ProcessId, StaticBuffer(in_buf), StaticBuffer(dest_addrs))
        0x0020 => {
            let fd = buffer.get(&mut system.memory, 1);
            let len = (buffer.get(&mut system.memory, 2) as usize).min(MAX_IO_LEN);
            let flags = buffer.get(&mut system.memory, 3);
            let addr_len = buffer.get(&mut system.memory, 4) as usize;
            let total_addr_len = (buffer.get(&mut system.memory, 5) as usize).min(MAX_IO_LEN);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            if addr_len == 0 {
                buffer.reply(&mut system.memory, command, &[CTR_EINVAL as u32]);
                return true;
            }
            let data = read_input_static(system, buffer, 8, len);
            let addrs = read_input_static(system, buffer, 10, total_addr_len);
            let count = (addrs.len() / addr_len).max(1);
            let mut last_ret = 0i32;
            for i in 0..count {
                let start = i * addr_len;
                let slice = addrs.get(start..start + addr_len);
                if let Some(addr_slice) = slice {
                    last_ret = send_to_impl(
                        &mut system.services.soc,
                        fd,
                        &data,
                        flags,
                        Some(addr_slice),
                    );
                    if last_ret < 0 {
                        break;
                    }
                }
            }
            buffer.reply(&mut system.memory, command, &[last_ret as u32]);
            true
        }
        // CloseSockets(ProcessId)
        0x0021 => {
            if !check_initialized(system, buffer, command, pid) {
                return true;
            }
            close_process_sockets(system, pid);
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // AddGlobalSocket(fd)
        0x0023 => {
            let fd = buffer.get(&mut system.memory, 1);
            if !validate_fd(system, buffer, command, pid, fd) {
                return true;
            }
            if let Some(meta) = system.services.soc.sockets_meta.get_mut(&fd) {
                meta.is_global = true;
            }
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        _ => false,
    }
}

fn check_initialized(system: &mut System, buffer: &CommandBuffer, command: u16, pid: u32) -> bool {
    if !system.services.soc.initialized_processes.contains(&pid) {
        buffer.reply_error(&mut system.memory, command, errors::SOC_NOT_INITIALIZED.0);
        return false;
    }
    true
}

fn validate_fd(
    system: &mut System,
    buffer: &CommandBuffer,
    command: u16,
    pid: u32,
    fd: u32,
) -> bool {
    if !check_initialized(system, buffer, command, pid) {
        return false;
    }
    let Some(meta) = system.services.soc.sockets_meta.get(&fd) else {
        buffer.reply_error(&mut system.memory, command, errors::SOC_INVALID_FD.0);
        return false;
    };
    if meta.owner_process != pid && !meta.is_global {
        buffer.reply_error(&mut system.memory, command, errors::SOC_WRONG_PROCESS.0);
        return false;
    }
    true
}

fn alloc_fd(soc: &mut SocState) -> u32 {
    let mut fd = soc.next_fd.max(1);
    while soc.sockets_meta.contains_key(&fd) {
        fd = fd.wrapping_add(1).max(1);
    }
    soc.next_fd = fd.wrapping_add(1).max(1);
    fd
}

fn is_blocking(soc: &SocState, fd: u32) -> bool {
    soc.sockets_meta.get(&fd).is_none_or(|m| m.blocking)
}

fn close_fd_and_wake(system: &mut System, fd: u32) {
    system.services.soc.sockets_meta.remove(&fd);
    system.services.soc.runtime.sockets.remove(&fd);

    let pending = std::mem::take(&mut system.services.soc.runtime.pending_ops);
    let mut keep = Vec::new();
    for mut op in pending {
        if !op.kind.references_fd(fd) {
            keep.push(op);
            continue;
        }
        if !thread_waiting_on(system, op.thread, op.event) {
            system.kernel.objects.release(op.event);
            continue;
        }
        let buf = CommandBuffer::new(op.tls);
        match &mut op.kind {
            PendingOpKind::Poll { entries, .. } => {
                let mut ready = 0usize;
                for entry in entries.iter_mut() {
                    if entry.fd == fd {
                        entry.revents = CTR_POLLNVAL;
                    }
                    if entry.revents != 0 {
                        ready += 1;
                    }
                }
                let raw = encode_pollfds(entries);
                write_static_reply_with_words(
                    system,
                    &buf,
                    0x0014,
                    op.tls,
                    &[ready.max(1) as u32],
                    Some((0, &raw)),
                    None,
                );
            }
            PendingOpKind::RecvFrom {
                addr_len,
                other_buf,
                ..
            } => {
                if let Some((mapped_desc, out_ptr)) = other_buf {
                    finish_recvfrom_other(
                        system,
                        &buf,
                        op.tls,
                        Err(CTR_EBADF),
                        *addr_len as usize,
                        *mapped_desc,
                        *out_ptr,
                    );
                } else {
                    finish_recvfrom(system, &buf, op.tls, Err(CTR_EBADF), 0, *addr_len as usize);
                }
            }
            PendingOpKind::Accept { max_addr_len, .. } => {
                finish_accept(system, &buf, op.tls, Err(CTR_EBADF), *max_addr_len as usize);
            }
            PendingOpKind::Connect { .. } => {
                buf.reply(&mut system.memory, 0x0006, &[CTR_EBADF as u32]);
            }
            PendingOpKind::GetHostByName { .. } | PendingOpKind::GetAddrInfo { .. } => {}
        }
        complete_pending_op(system, op.event);
    }
    system.services.soc.runtime.pending_ops.extend(keep);
}

fn close_process_sockets(system: &mut System, pid: u32) {
    let fds: Vec<u32> = system
        .services
        .soc
        .sockets_meta
        .iter()
        .filter(|(_, m)| m.owner_process == pid)
        .map(|(&fd, _)| fd)
        .collect();
    for fd in fds {
        close_fd_and_wake(system, fd);
    }
}

fn wake_fd_readers_on_shutdown(system: &mut System, fd: u32) {
    let pending = std::mem::take(&mut system.services.soc.runtime.pending_ops);
    let mut keep = Vec::new();
    for mut op in pending {
        if !thread_waiting_on(system, op.thread, op.event) {
            system.kernel.objects.release(op.event);
            continue;
        }
        match &mut op.kind {
            PendingOpKind::RecvFrom {
                fd: op_fd,
                addr_len,
                other_buf,
                ..
            } if *op_fd == fd => {
                let buf = CommandBuffer::new(op.tls);
                if let Some((mapped_desc, out_ptr)) = other_buf {
                    finish_recvfrom_other(
                        system,
                        &buf,
                        op.tls,
                        Ok((Vec::new(), None)),
                        *addr_len as usize,
                        *mapped_desc,
                        *out_ptr,
                    );
                } else {
                    finish_recvfrom(
                        system,
                        &buf,
                        op.tls,
                        Ok((Vec::new(), None)),
                        0,
                        *addr_len as usize,
                    );
                }
                complete_pending_op(system, op.event);
            }
            PendingOpKind::Poll { entries, .. } if entries.iter().any(|e| e.fd == fd) => {
                let buf = CommandBuffer::new(op.tls);
                let ready = evaluate_poll(&mut system.services.soc, entries).max(1);
                let raw = encode_pollfds(entries);
                write_static_reply_with_words(
                    system,
                    &buf,
                    0x0014,
                    op.tls,
                    &[ready as u32],
                    Some((0, &raw)),
                    None,
                );
                complete_pending_op(system, op.event);
            }
            _ => keep.push(op),
        }
    }
    system.services.soc.runtime.pending_ops.extend(keep);
}

fn read_input_static(
    system: &mut System,
    buffer: &CommandBuffer,
    desc_index: u32,
    max_len: usize,
) -> Vec<u8> {
    let desc_size = match Descriptor::parse(buffer.get(&mut system.memory, desc_index)) {
        Descriptor::StaticBuffer { size, .. } => size as usize,
        _ => max_len,
    };
    let ptr = buffer.get(&mut system.memory, desc_index + 1);
    let len = max_len.min(desc_size).min(MAX_IO_LEN);
    let mut bytes = vec![0u8; len];
    if !bytes.is_empty() && ptr != 0 {
        system.memory.read_bytes(ptr, &mut bytes);
    }
    bytes
}

fn write_static_reply_with_words(
    system: &mut System,
    buffer: &CommandBuffer,
    command: u16,
    tls: VAddr,
    extra_words: &[u32],
    slot0: Option<(u32, &[u8])>,
    slot1: Option<(u32, &[u8])>,
) {
    let translate_words = match (&slot0, &slot1) {
        (Some(_), Some(_)) => 4,
        (Some(_), None) | (None, Some(_)) => 2,
        (None, None) => 0,
    };
    let normal_words = 1 + extra_words.len() as u32;
    buffer.set(
        &mut system.memory,
        0,
        Header::new(command, normal_words, translate_words).0,
    );
    buffer.set(&mut system.memory, 1, 0);
    for (i, &w) in extra_words.iter().enumerate() {
        buffer.set(&mut system.memory, 2 + i as u32, w);
    }

    let mut idx = 2 + extra_words.len() as u32;
    for slot in [slot0, slot1].into_iter().flatten() {
        let (buf_id, bytes) = slot;
        let (out_ptr, out_cap) = buffer.static_buffer(&mut system.memory, tls, buf_id);
        let written = bytes.len().min(out_cap as usize);
        if written > 0 && out_ptr != 0 {
            system.memory.write_bytes(out_ptr, &bytes[..written]);
        }
        buffer.set(
            &mut system.memory,
            idx,
            Descriptor::static_buffer(written as u32, buf_id),
        );
        buffer.set(&mut system.memory, idx + 1, out_ptr);
        idx += 2;
    }
}

// --- Socket Operations ----------------------------------------------------

fn decode_sockaddr(bytes: &[u8]) -> Result<SocketAddrV4, i32> {
    if bytes.len() < CTR_SOCKADDR_IN_SIZE {
        return Err(CTR_EINVAL);
    }
    let family = bytes[1] as u32;
    if family == CTR_AF_INET {
        let port = u16::from_be_bytes([bytes[2], bytes[3]]);
        let ip = Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]);
        Ok(SocketAddrV4::new(ip, port))
    } else if family == CTR_AF_UNSPEC {
        Err(CTR_EAFNOSUPPORT)
    } else {
        Err(CTR_EAFNOSUPPORT)
    }
}

fn encode_sockaddr(addr: SocketAddrV4) -> [u8; CTR_SOCKADDR_IN_SIZE] {
    let mut out = [0u8; CTR_SOCKADDR_IN_SIZE];
    out[0] = CTR_SOCKADDR_IN_SIZE as u8;
    out[1] = CTR_AF_INET as u8;
    out[2..4].copy_from_slice(&addr.port().to_be_bytes());
    out[4..8].copy_from_slice(&addr.ip().octets());
    out
}

fn bind_impl(soc: &mut SocState, fd: u32, addr: SocketAddrV4) -> i32 {
    if let Some(port_check) = (addr.port() != 0).then_some(addr) {
        let conflict = soc.runtime.sockets.iter().any(|(&other_fd, rt)| {
            other_fd != fd
                && !rt.opts.reuse_addr
                && matches!(
                    rt.kind,
                    SocketKind::UnboundTcp {
                        bound_addr: Some(a)
                    } if a == port_check
                )
        });
        if conflict {
            return CTR_EADDRINUSE;
        }
    }

    let Some(rt) = soc.runtime.sockets.get_mut(&fd) else {
        return CTR_ECONNRESET;
    };
    match &mut rt.kind {
        SocketKind::UnboundUdp => match UdpSocket::bind(addr) {
            Ok(socket) => {
                let _ = socket.set_nonblocking(true);
                rt.kind = SocketKind::Udp {
                    socket,
                    connected_peer: None,
                };
                rt.apply_opts();
                0
            }
            Err(e) => translate_io_error(&e),
        },
        SocketKind::Udp { .. } => CTR_EINVAL,
        SocketKind::UnboundTcp { bound_addr } => {
            if bound_addr.is_some() {
                CTR_EINVAL
            } else {
                *bound_addr = Some(addr);
                0
            }
        }
        SocketKind::Tcp { .. }
        | SocketKind::TcpConnecting { .. }
        | SocketKind::TcpListener { .. }
        | SocketKind::TcpError(_) => CTR_EINVAL,
    }
}

fn listen_impl(soc: &mut SocState, fd: u32) -> i32 {
    let Some(rt) = soc.runtime.sockets.get_mut(&fd) else {
        return CTR_ECONNRESET;
    };
    match &rt.kind {
        SocketKind::UnboundTcp { bound_addr } => {
            let bind_to = bound_addr.unwrap_or_else(|| SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
            match TcpListener::bind(bind_to) {
                Ok(listener) => {
                    let _ = listener.set_nonblocking(true);
                    rt.kind = SocketKind::TcpListener {
                        listener,
                        pending_accept: VecDeque::new(),
                    };
                    rt.apply_opts();
                    0
                }
                Err(e) => translate_io_error(&e),
            }
        }
        SocketKind::TcpListener { .. } => 0,
        _ => CTR_EOPNOTSUPP,
    }
}

fn try_accept_impl(
    soc: &mut SocState,
    fd: u32,
    pid: u32,
) -> Result<(u32, SocketAddrV4), i32> {
    let accepted = {
        let Some(rt) = soc.runtime.sockets.get_mut(&fd) else {
            return Err(CTR_ECONNRESET);
        };
        let SocketKind::TcpListener {
            listener,
            pending_accept,
        } = &mut rt.kind
        else {
            return Err(CTR_EINVAL);
        };
        if let Some(pair) = pending_accept.pop_front() {
            Ok(pair)
        } else {
            listener.accept().map_err(|e| translate_io_error(&e))
        }
    }?;

    let (stream, addr) = accepted;
    let _ = stream.set_nonblocking(true);
    let peer_v4 = match addr {
        SocketAddr::V4(v4) => v4,
        SocketAddr::V6(_) => SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, addr.port()),
    };

    let child_fd = alloc_fd(soc);
    soc.sockets_meta.insert(
        child_fd,
        SocketMeta {
            owner_process: pid,
            is_global: false,
            blocking: true,
            sock_type: CTR_SOCK_STREAM,
        },
    );
    soc.runtime
        .sockets
        .insert(child_fd, SocketRuntime::new(SocketKind::Tcp { stream }));
    Ok((child_fd, peer_v4))
}

fn finish_accept(
    system: &mut System,
    buffer: &CommandBuffer,
    tls: VAddr,
    outcome: Result<(u32, SocketAddrV4), i32>,
    max_addr_len: usize,
) {
    match outcome {
        Ok((child_fd, peer)) => {
            let encoded = encode_sockaddr(peer);
            let len = encoded.len().min(max_addr_len);
            write_static_reply_with_words(
                system,
                buffer,
                0x0004,
                tls,
                &[child_fd],
                Some((0, &encoded[..len])),
                None,
            );
        }
        Err(err) => {
            let zeros = vec![0u8; CTR_SOCKADDR_IN_SIZE.min(max_addr_len)];
            write_static_reply_with_words(
                system,
                buffer,
                0x0004,
                tls,
                &[err as u32],
                Some((0, &zeros)),
                None,
            );
        }
    }
}

fn ensure_udp_bound(rt: &mut SocketRuntime) -> Result<(), i32> {
    if matches!(rt.kind, SocketKind::UnboundUdp) {
        let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
            .map_err(|e| translate_io_error(&e))?;
        let _ = sock.set_nonblocking(true);
        rt.kind = SocketKind::Udp {
            socket: sock,
            connected_peer: None,
        };
        rt.apply_opts();
    }
    Ok(())
}

fn start_connect_impl(
    soc: &mut SocState,
    fd: u32,
    addr: SocketAddrV4,
    blocking: bool,
) -> Result<i32, ()> {
    let Some(rt) = soc.runtime.sockets.get_mut(&fd) else {
        return Ok(CTR_ECONNRESET);
    };
    rt.advance_connect();
    match &mut rt.kind {
        SocketKind::UnboundUdp => {
            if let Err(e) = ensure_udp_bound(rt) {
                return Ok(e);
            }
            if let SocketKind::Udp {
                socket,
                connected_peer,
            } = &mut rt.kind
            {
                if let Err(e) = socket.connect(addr) {
                    return Ok(translate_io_error(&e));
                }
                *connected_peer = Some(addr);
            }
            Ok(0)
        }
        SocketKind::Udp {
            socket,
            connected_peer,
        } => {
            if let Err(e) = socket.connect(addr) {
                return Ok(translate_io_error(&e));
            }
            *connected_peer = Some(addr);
            Ok(0)
        }
        SocketKind::UnboundTcp { .. } | SocketKind::TcpError(_) => {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let res = TcpStream::connect(addr).map_err(|e| translate_io_error(&e));
                let _ = tx.send(res);
            });
            rt.kind = SocketKind::TcpConnecting { rx, peer: addr };
            if blocking {
                Err(())
            } else {
                Ok(CTR_EINPROGRESS)
            }
        }
        SocketKind::TcpConnecting { .. } => {
            if blocking {
                Err(())
            } else {
                Ok(CTR_EALREADY)
            }
        }
        SocketKind::Tcp { .. } => Ok(CTR_EISCONN),
        SocketKind::TcpListener { .. } => Ok(CTR_EINVAL),
    }
}

fn try_recv_from_impl(
    soc: &mut SocState,
    fd: u32,
    len: usize,
    flags: u32,
) -> Result<(Vec<u8>, Option<SocketAddrV4>), i32> {
    let Some(rt) = soc.runtime.sockets.get_mut(&fd) else {
        return Err(CTR_ECONNRESET);
    };
    rt.advance_connect();
    if rt.shutdown_rd {
        return Ok((Vec::new(), None));
    }
    let peek = (flags & CTR_MSG_PEEK) != 0;
    let mut buf = vec![0u8; len];

    match &mut rt.kind {
        SocketKind::UnboundUdp => Err(CTR_EAGAIN),
        SocketKind::Udp {
            socket,
            connected_peer,
        } => {
            let res = if connected_peer.is_some() {
                if peek {
                    socket.peek(&mut buf).map(|n| (n, *connected_peer))
                } else {
                    socket.recv(&mut buf).map(|n| (n, *connected_peer))
                }
            } else if peek {
                socket.peek_from(&mut buf).map(|(n, addr)| (n, as_v4(addr)))
            } else {
                socket.recv_from(&mut buf).map(|(n, addr)| (n, as_v4(addr)))
            };
            match res {
                Ok((n, src)) => {
                    buf.truncate(n);
                    Ok((buf, src))
                }
                Err(e) => Err(translate_io_error(&e)),
            }
        }
        SocketKind::Tcp { stream } => {
            let peer = stream.peer_addr().ok().and_then(as_v4);
            let res = if len == 0 {
                Ok(0)
            } else if peek {
                stream.peek(&mut buf)
            } else {
                stream.read(&mut buf)
            };
            match res {
                Ok(n) => {
                    buf.truncate(n);
                    Ok((buf, peer))
                }
                Err(e) => Err(translate_io_error(&e)),
            }
        }
        SocketKind::TcpConnecting { .. } => Err(CTR_EAGAIN),
        SocketKind::TcpError(err) => Err(*err),
        SocketKind::UnboundTcp { .. } | SocketKind::TcpListener { .. } => Err(CTR_ENOTCONN),
    }
}

fn finish_recvfrom_other(
    system: &mut System,
    buffer: &CommandBuffer,
    tls: VAddr,
    outcome: Result<(Vec<u8>, Option<SocketAddrV4>), i32>,
    addr_len: usize,
    mapped_desc: u32,
    out_ptr: VAddr,
) {
    let (addr_out_ptr, addr_out_cap) = buffer.static_buffer(&mut system.memory, tls, 0);
    let addr_max = addr_len.min(addr_out_cap as usize);
    let (ret_word, addr_written) = match outcome {
        Ok((data, src_opt)) => {
            if !data.is_empty() && out_ptr != 0 {
                system.memory.write_bytes(out_ptr, &data);
            }
            let addr_bytes = if let Some(src) = src_opt.filter(|_| addr_max > 0) {
                let encoded = encode_sockaddr(src);
                let n = encoded.len().min(addr_max);
                if addr_out_ptr != 0 {
                    system.memory.write_bytes(addr_out_ptr, &encoded[..n]);
                }
                n
            } else {
                0
            };
            (data.len() as i32 as u32, addr_bytes)
        }
        Err(err) => (err as u32, 0),
    };

    buffer.set(&mut system.memory, 0, Header::new(0x0007, 2, 4).0);
    buffer.set(&mut system.memory, 1, 0);
    buffer.set(&mut system.memory, 2, ret_word);
    buffer.set(
        &mut system.memory,
        3,
        Descriptor::static_buffer(addr_written as u32, 0),
    );
    buffer.set(&mut system.memory, 4, addr_out_ptr);
    buffer.set(&mut system.memory, 5, mapped_desc);
    buffer.set(&mut system.memory, 6, out_ptr);
}

fn finish_recvfrom(
    system: &mut System,
    buffer: &CommandBuffer,
    tls: VAddr,
    outcome: Result<(Vec<u8>, Option<SocketAddrV4>), i32>,
    max_data_len: usize,
    addr_len: usize,
) {
    let (data_out_ptr, data_out_cap) = buffer.static_buffer(&mut system.memory, tls, 0);
    let (addr_out_ptr, addr_out_cap) = buffer.static_buffer(&mut system.memory, tls, 1);
    let data_cap = max_data_len.min(data_out_cap as usize);
    let addr_cap = addr_len.min(addr_out_cap as usize);

    let (ret_word, total_received, data_written, addr_written) = match outcome {
        Ok((data, src_opt)) => {
            let n = data.len().min(data_cap);
            if n > 0 && data_out_ptr != 0 {
                system.memory.write_bytes(data_out_ptr, &data[..n]);
            }
            let addr_bytes = if let Some(src) = src_opt.filter(|_| addr_cap > 0) {
                let encoded = encode_sockaddr(src);
                let a = encoded.len().min(addr_cap);
                if addr_out_ptr != 0 {
                    system.memory.write_bytes(addr_out_ptr, &encoded[..a]);
                }
                a
            } else {
                0
            };
            (n as u32, n as u32, n as u32, addr_bytes as u32)
        }
        Err(err) => (err as u32, 0, 0, 0),
    };

    buffer.set(&mut system.memory, 0, Header::new(0x0008, 3, 4).0);
    buffer.set(&mut system.memory, 1, 0);
    buffer.set(&mut system.memory, 2, ret_word);
    buffer.set(&mut system.memory, 3, total_received);
    buffer.set(
        &mut system.memory,
        4,
        Descriptor::static_buffer(data_written, 0),
    );
    buffer.set(&mut system.memory, 5, data_out_ptr);
    buffer.set(
        &mut system.memory,
        6,
        Descriptor::static_buffer(addr_written, 1),
    );
    buffer.set(&mut system.memory, 7, addr_out_ptr);
}

fn send_to_impl(
    soc: &mut SocState,
    fd: u32,
    data: &[u8],
    _flags: u32,
    dest_addr: Option<&[u8]>,
) -> i32 {
    let dest = match dest_addr {
        Some(bytes) if !bytes.is_empty() => match decode_sockaddr(bytes) {
            Ok(a) => Some(a),
            Err(e) => return e,
        },
        _ => None,
    };

    let Some(rt) = soc.runtime.sockets.get_mut(&fd) else {
        return CTR_ECONNRESET;
    };
    rt.advance_connect();
    if rt.shutdown_wr {
        return CTR_EPIPE;
    }

    match &mut rt.kind {
        SocketKind::UnboundUdp => {
            if let Err(e) = ensure_udp_bound(rt) {
                return e;
            }
            send_to_impl(soc, fd, data, _flags, dest_addr)
        }
        SocketKind::Udp {
            socket,
            connected_peer,
        } => {
            let res = if let Some(target) = dest {
                if connected_peer.is_some() {
                    socket.send(data)
                } else {
                    socket.send_to(data, target)
                }
            } else if connected_peer.is_some() {
                socket.send(data)
            } else {
                return CTR_EDESTADDRREQ;
            };
            match res {
                Ok(n) => n as i32,
                Err(e) => translate_io_error(&e),
            }
        }
        SocketKind::Tcp { stream } => match stream.write(data) {
            Ok(n) => n as i32,
            Err(e) => translate_io_error(&e),
        },
        SocketKind::TcpConnecting { .. } => CTR_EAGAIN,
        SocketKind::TcpError(err) => *err,
        SocketKind::UnboundTcp { .. } | SocketKind::TcpListener { .. } => CTR_ENOTCONN,
    }
}

fn shutdown_impl(system: &mut System, fd: u32, how: i32) -> i32 {
    let shut = match how {
        CTR_SHUT_RD => Shutdown::Read,
        CTR_SHUT_WR => Shutdown::Write,
        CTR_SHUT_RDWR => Shutdown::Both,
        _ => return CTR_EINVAL,
    };
    let Some(rt) = system.services.soc.runtime.sockets.get_mut(&fd) else {
        return CTR_ECONNRESET;
    };
    match how {
        CTR_SHUT_RD => rt.shutdown_rd = true,
        CTR_SHUT_WR => rt.shutdown_wr = true,
        CTR_SHUT_RDWR => {
            rt.shutdown_rd = true;
            rt.shutdown_wr = true;
        }
        _ => {}
    }
    let ret = match &rt.kind {
        SocketKind::Tcp { stream } => match stream.shutdown(shut) {
            Ok(()) => 0,
            Err(e) => translate_io_error(&e),
        },
        _ => 0,
    };
    if matches!(how, CTR_SHUT_RD | CTR_SHUT_RDWR) {
        wake_fd_readers_on_shutdown(system, fd);
    }
    ret
}

// --- Poll Evaluation & Encoding -------------------------------------------

fn decode_pollfds(bytes: &[u8], nfds: usize) -> Result<Vec<PollEntry>, ()> {
    if bytes.len() < nfds * CTR_POLLFD_SIZE {
        return Err(());
    }
    let mut out = Vec::with_capacity(nfds);
    for i in 0..nfds {
        let off = i * CTR_POLLFD_SIZE;
        let fd = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
        let mut events = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap());
        let mut libctru_wr_bug = false;
        if (events & CTR_POLLWRNORM) == 0 && (events & CTR_POLLWRBAND) != 0 {
            events = (events & !CTR_POLLWRBAND) | CTR_POLLWRNORM;
            libctru_wr_bug = true;
        }
        out.push(PollEntry {
            fd,
            events,
            revents: 0,
            libctru_wr_bug,
        });
    }
    Ok(out)
}

fn encode_pollfds(entries: &[PollEntry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * CTR_POLLFD_SIZE);
    for entry in entries {
        out.extend_from_slice(&entry.fd.to_le_bytes());
        let mut orig_events = entry.events;
        if entry.libctru_wr_bug {
            orig_events = (orig_events & !CTR_POLLWRNORM) | CTR_POLLWRBAND;
        }
        out.extend_from_slice(&orig_events.to_le_bytes());
        out.extend_from_slice(&entry.revents.to_le_bytes());
    }
    out
}

fn evaluate_poll(soc: &mut SocState, entries: &mut [PollEntry]) -> usize {
    let mut ready_count = 0usize;
    let mut peek_byte = [0u8; 1];

    for entry in entries.iter_mut() {
        entry.revents = 0;
        let Some(rt) = soc.runtime.sockets.get_mut(&entry.fd) else {
            entry.revents = CTR_POLLERR | CTR_POLLHUP;
            ready_count += 1;
            continue;
        };
        rt.advance_connect();

        let want_read = (entry.events & (CTR_POLLRDNORM | CTR_POLLRDBAND | CTR_POLLPRI)) != 0;
        let want_write = (entry.events & CTR_POLLWRNORM) != 0;

        match &mut rt.kind {
            SocketKind::UnboundUdp => {
                if want_write {
                    entry.revents |= if entry.libctru_wr_bug {
                        CTR_POLLWRBAND
                    } else {
                        CTR_POLLWRNORM
                    };
                }
            }
            SocketKind::Udp { socket, .. } => {
                if want_read {
                    match socket.peek_from(&mut peek_byte) {
                        Ok(_) => entry.revents |= CTR_POLLRDNORM,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) if e.raw_os_error() == Some(10040) => {
                            // WSAEMSGSIZE on 1-byte peek proves a datagram is waiting.
                            entry.revents |= CTR_POLLRDNORM;
                        }
                        Err(e) => {
                            rt.last_error = (-translate_io_error(&e)).max(1);
                            entry.revents |= CTR_POLLERR;
                        }
                    }
                }
                if want_write && !rt.shutdown_wr {
                    entry.revents |= if entry.libctru_wr_bug {
                        CTR_POLLWRBAND
                    } else {
                        CTR_POLLWRNORM
                    };
                }
            }
            SocketKind::UnboundTcp { .. } => {}
            SocketKind::TcpConnecting { .. } => {}
            SocketKind::Tcp { stream } => {
                if want_read {
                    if rt.shutdown_rd {
                        entry.revents |= CTR_POLLRDNORM | CTR_POLLHUP;
                    } else {
                        match stream.peek(&mut peek_byte) {
                            Ok(n) if n > 0 => entry.revents |= CTR_POLLRDNORM,
                            Ok(_) => entry.revents |= CTR_POLLRDNORM | CTR_POLLHUP,
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                            Err(e) => {
                                rt.last_error = (-translate_io_error(&e)).max(1);
                                entry.revents |= CTR_POLLERR | CTR_POLLHUP;
                            }
                        }
                    }
                }
                if want_write && !rt.shutdown_wr {
                    entry.revents |= if entry.libctru_wr_bug {
                        CTR_POLLWRBAND
                    } else {
                        CTR_POLLWRNORM
                    };
                }
            }
            SocketKind::TcpListener {
                listener,
                pending_accept,
            } => {
                if want_read {
                    if pending_accept.is_empty() {
                        match listener.accept() {
                            Ok((stream, addr)) => {
                                let _ = stream.set_nonblocking(true);
                                pending_accept.push_back((stream, addr));
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                            Err(e) => {
                                rt.last_error = (-translate_io_error(&e)).max(1);
                                entry.revents |= CTR_POLLERR;
                            }
                        }
                    }
                    if !pending_accept.is_empty() {
                        entry.revents |= CTR_POLLRDNORM;
                    }
                }
            }
            SocketKind::TcpError(_) => {
                entry.revents |= CTR_POLLERR | CTR_POLLHUP;
                if want_write {
                    entry.revents |= if entry.libctru_wr_bug {
                        CTR_POLLWRBAND
                    } else {
                        CTR_POLLWRNORM
                    };
                }
            }
        }

        if entry.revents != 0 {
            ready_count += 1;
        }
    }
    ready_count
}

// --- GetSockName / GetPeerName / SockOpts ---------------------------------

fn as_v4(addr: SocketAddr) -> Option<SocketAddrV4> {
    match addr {
        SocketAddr::V4(v4) => Some(v4),
        SocketAddr::V6(_) => None,
    }
}

fn getsockname_impl(soc: &mut SocState, fd: u32) -> Result<SocketAddrV4, i32> {
    let Some(rt) = soc.runtime.sockets.get_mut(&fd) else {
        return Err(CTR_ECONNRESET);
    };
    rt.advance_connect();
    match &rt.kind {
        SocketKind::UnboundUdp => Ok(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        SocketKind::Udp { socket, .. } => socket
            .local_addr()
            .map_err(|e| translate_io_error(&e))
            .map(|a| as_v4(a).unwrap_or_else(|| SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, a.port()))),
        SocketKind::UnboundTcp { bound_addr } => {
            Ok(bound_addr.unwrap_or_else(|| SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)))
        }
        SocketKind::TcpConnecting { .. } => Ok(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        SocketKind::Tcp { stream } => stream
            .local_addr()
            .map_err(|e| translate_io_error(&e))
            .map(|a| as_v4(a).unwrap_or_else(|| SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, a.port()))),
        SocketKind::TcpListener { listener, .. } => listener
            .local_addr()
            .map_err(|e| translate_io_error(&e))
            .map(|a| as_v4(a).unwrap_or_else(|| SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, a.port()))),
        SocketKind::TcpError(e) => Err(*e),
    }
}

fn getpeername_impl(soc: &mut SocState, fd: u32) -> Result<SocketAddrV4, i32> {
    let Some(rt) = soc.runtime.sockets.get_mut(&fd) else {
        return Err(CTR_ECONNRESET);
    };
    rt.advance_connect();
    match &rt.kind {
        SocketKind::Udp {
            connected_peer: Some(peer),
            ..
        } => Ok(*peer),
        SocketKind::Tcp { stream } => stream
            .peer_addr()
            .map_err(|e| translate_io_error(&e))
            .map(|a| as_v4(a).unwrap_or_else(|| SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, a.port()))),
        SocketKind::TcpConnecting { peer, .. } => Ok(*peer),
        SocketKind::TcpError(e) => Err(*e),
        _ => Err(CTR_ENOTCONN),
    }
}

fn encode_opt_int(val: i32, optlen: usize) -> Vec<u8> {
    match optlen {
        1 => vec![val as u8],
        2 => (val as u16).to_le_bytes().to_vec(),
        4 => (val as u32).to_le_bytes().to_vec(),
        other => {
            let mut v = vec![0u8; other];
            let le = (val as u32).to_le_bytes();
            let n = other.min(4);
            v[..n].copy_from_slice(&le[..n]);
            v
        }
    }
}

fn decode_opt_int(optval: &[u8]) -> Option<i32> {
    match optval.len() {
        1 => Some(optval[0] as i32),
        2 => Some(u16::from_le_bytes([optval[0], optval[1]]) as i32),
        4 => Some(i32::from_le_bytes(optval[0..4].try_into().unwrap())),
        _ => None,
    }
}

fn getsockopt_impl(
    soc: &mut SocState,
    fd: u32,
    level: u32,
    optname: i32,
    optlen: usize,
) -> (i32, Vec<u8>) {
    if optname < 0 {
        return (CTR_EINVAL, Vec::new());
    }
    let sock_type = soc.sockets_meta.get(&fd).map_or(0, |m| m.sock_type as i32);
    let Some(rt) = soc.runtime.sockets.get_mut(&fd) else {
        return (CTR_ECONNRESET, Vec::new());
    };
    rt.advance_connect();

    match (level, optname) {
        (CTR_SOL_SOCKET, CTR_SO_ERROR) => {
            let err = rt.last_error;
            rt.last_error = 0;
            (0, encode_opt_int(err, optlen.max(1)))
        }
        (CTR_SOL_SOCKET, CTR_SO_TYPE) => (0, encode_opt_int(sock_type, optlen.max(1))),
        (CTR_SOL_SOCKET, CTR_SO_REUSEADDR) => {
            (0, encode_opt_int(i32::from(rt.opts.reuse_addr), optlen.max(1)))
        }
        (CTR_SOL_SOCKET, CTR_SO_BROADCAST) => {
            (0, encode_opt_int(i32::from(rt.opts.broadcast), optlen.max(1)))
        }
        (CTR_SOL_SOCKET, CTR_SO_OOBINLINE) => {
            (0, encode_opt_int(i32::from(rt.opts.oob_inline), optlen.max(1)))
        }
        (CTR_SOL_SOCKET, CTR_SO_SNDBUF) => (0, encode_opt_int(rt.opts.sndbuf as i32, optlen.max(1))),
        (CTR_SOL_SOCKET, CTR_SO_RCVBUF) => (0, encode_opt_int(rt.opts.rcvbuf as i32, optlen.max(1))),
        (CTR_SOL_SOCKET, CTR_SO_LINGER) => {
            let mut out = [0u8; 8];
            out[0..4].copy_from_slice(&rt.opts.linger.0.to_le_bytes());
            out[4..8].copy_from_slice(&rt.opts.linger.1.to_le_bytes());
            let n = optlen.min(8);
            (0, out[..n].to_vec())
        }
        (CTR_SOL_IP, CTR_IP_TTL) => (0, encode_opt_int(rt.opts.ttl.unwrap_or(64) as i32, optlen.max(1))),
        (CTR_SOL_IP, CTR_IP_TOS) => (0, encode_opt_int(rt.opts.tos as i32, optlen.max(1))),
        (CTR_SOL_TCP, CTR_TCP_NODELAY) => {
            (0, encode_opt_int(i32::from(rt.opts.nodelay), optlen.max(1)))
        }
        _ => (CTR_ENOPROTOOPT, Vec::new()),
    }
}

fn setsockopt_impl(
    soc: &mut SocState,
    fd: u32,
    level: u32,
    optname: i32,
    optval: &[u8],
) -> i32 {
    if optname < 0 {
        return CTR_EINVAL;
    }
    let Some(rt) = soc.runtime.sockets.get_mut(&fd) else {
        return CTR_ECONNRESET;
    };
    match (level, optname) {
        (CTR_SOL_SOCKET, CTR_SO_REUSEADDR) => {
            let Some(v) = decode_opt_int(optval) else {
                return CTR_EINVAL;
            };
            rt.opts.reuse_addr = v != 0;
            0
        }
        (CTR_SOL_SOCKET, CTR_SO_BROADCAST) => {
            let Some(v) = decode_opt_int(optval) else {
                return CTR_EINVAL;
            };
            rt.opts.broadcast = v != 0;
            rt.apply_opts();
            0
        }
        (CTR_SOL_SOCKET, CTR_SO_OOBINLINE) => {
            let Some(v) = decode_opt_int(optval) else {
                return CTR_EINVAL;
            };
            rt.opts.oob_inline = v != 0;
            0
        }
        (CTR_SOL_SOCKET, CTR_SO_SNDBUF) => {
            let Some(v) = decode_opt_int(optval) else {
                return CTR_EINVAL;
            };
            rt.opts.sndbuf = (v.max(1024)) as u32;
            0
        }
        (CTR_SOL_SOCKET, CTR_SO_RCVBUF) => {
            let Some(v) = decode_opt_int(optval) else {
                return CTR_EINVAL;
            };
            rt.opts.rcvbuf = (v.max(1024)) as u32;
            0
        }
        (CTR_SOL_SOCKET, CTR_SO_LINGER) => {
            if optval.len() < 8 {
                return CTR_EINVAL;
            }
            let onoff = u32::from_le_bytes(optval[0..4].try_into().unwrap());
            let linger = u32::from_le_bytes(optval[4..8].try_into().unwrap());
            rt.opts.linger = (onoff, linger);
            0
        }
        (CTR_SOL_IP, CTR_IP_TTL) => {
            let Some(v) = decode_opt_int(optval) else {
                return CTR_EINVAL;
            };
            let ttl = if v == 0 { 64 } else { v.max(1) as u32 };
            rt.opts.ttl = Some(ttl);
            rt.apply_opts();
            0
        }
        (CTR_SOL_IP, CTR_IP_TOS) => {
            let Some(v) = decode_opt_int(optval) else {
                return CTR_EINVAL;
            };
            rt.opts.tos = v as u32;
            0
        }
        (CTR_SOL_TCP, CTR_TCP_NODELAY) => {
            let Some(v) = decode_opt_int(optval) else {
                return CTR_EINVAL;
            };
            rt.opts.nodelay = v != 0;
            rt.apply_opts();
            0
        }
        _ => {
            log::debug!("soc:U SetSockOpt unhandled level=0x{level:X} opt=0x{optname:X}");
            0
        }
    }
}

// --- DNS & Host Interface Info --------------------------------------------

fn c_str_from_bytes(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_owned()
}

fn try_resolve_fast(soc: &SocState, name: &str) -> Option<Vec<[u8; 4]>> {
    if let Some(&ip) = soc.dns_overrides.get(name) {
        return Some(vec![ip]);
    }
    if let Ok(ipv4) = name.parse::<Ipv4Addr>() {
        return Some(vec![ipv4.octets()]);
    }
    if name.eq_ignore_ascii_case("localhost") {
        return Some(vec![[127, 0, 0, 1]]);
    }
    None
}

fn resolve_ipv4_host(host: &str) -> Vec<[u8; 4]> {
    let Ok(addrs) = (host, 0u16).to_socket_addrs() else {
        return Vec::new();
    };
    let mut ips = Vec::new();
    for addr in addrs {
        if let IpAddr::V4(v4) = addr.ip() {
            let octets = v4.octets();
            if !ips.contains(&octets) {
                ips.push(octets);
                if ips.len() >= MAX_HOST_ENTRIES {
                    break;
                }
            }
        }
    }
    ips
}

fn encode_hostbyname_data(name: &str, ips: &[[u8; 4]]) -> Vec<u8> {
    let mut out = vec![0u8; HOSTBYNAME_DATA_SIZE];
    let count = ips.len().min(MAX_HOST_ENTRIES);
    out[0..2].copy_from_slice(&(CTR_AF_INET as u16).to_le_bytes());
    out[2..4].copy_from_slice(&4u16.to_le_bytes());
    out[4..6].copy_from_slice(&(count as u16).to_le_bytes());
    out[6..8].copy_from_slice(&0u16.to_le_bytes());
    let name_bytes = name.as_bytes();
    let n = name_bytes.len().min(255);
    out[8..8 + n].copy_from_slice(&name_bytes[..n]);
    const ADDRS_OFFSET: usize = 8 + 256 + MAX_HOST_ENTRIES * 256;
    for (i, ip) in ips.iter().take(count).enumerate() {
        let pos = ADDRS_OFFSET + i * 16;
        out[pos..pos + 4].copy_from_slice(ip);
    }
    out
}

fn finish_gethostbyname(
    system: &mut System,
    buffer: &CommandBuffer,
    tls: VAddr,
    name: &str,
    ips: &[[u8; 4]],
    out_buf_len: usize,
) {
    if ips.is_empty() {
        write_static_reply_with_words(
            system,
            buffer,
            0x000D,
            tls,
            &[CTR_EAI_NONAME as u32],
            Some((0, &[])),
            None,
        );
    } else {
        let data = encode_hostbyname_data(name, ips);
        let len = data.len().min(out_buf_len);
        write_static_reply_with_words(
            system,
            buffer,
            0x000D,
            tls,
            &[0],
            Some((0, &data[..len])),
            None,
        );
    }
}

fn parse_addrinfo_hints(bytes: &[u8]) -> (u32, u32, u32, u32) {
    if bytes.len() < 16 {
        return (0, 0, 0, 0);
    }
    let flags = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    let family = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let socktype = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let protocol = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    (flags, family, socktype, protocol)
}

#[allow(clippy::too_many_arguments)]
fn finish_getaddrinfo(
    system: &mut System,
    buffer: &CommandBuffer,
    tls: VAddr,
    res: Result<Vec<[u8; 4]>, i32>,
    port: u16,
    socktype: u32,
    protocol: u32,
    flags: u32,
    out_size: usize,
) {
    match res {
        Ok(ips) if !ips.is_empty() => {
            let count = ips.len() as u32;
            let mut out = vec![0u8; out_size];
            let mut pos = 0usize;
            for ip in ips {
                if pos + CTR_ADDRINFO_SIZE > out.len() {
                    break;
                }
                let entry = &mut out[pos..pos + CTR_ADDRINFO_SIZE];
                entry[0..4].copy_from_slice(&flags.to_le_bytes());
                entry[4..8].copy_from_slice(&CTR_AF_INET.to_le_bytes());
                entry[8..12].copy_from_slice(&socktype.to_le_bytes());
                entry[12..16].copy_from_slice(&protocol.to_le_bytes());
                entry[16..20].copy_from_slice(&(CTR_SOCKADDR_IN_SIZE as u32).to_le_bytes());
                let sa = encode_sockaddr(SocketAddrV4::new(Ipv4Addr::from(ip), port));
                entry[20 + 256..20 + 256 + CTR_SOCKADDR_IN_SIZE].copy_from_slice(&sa);
                pos += CTR_ADDRINFO_SIZE;
            }
            write_static_reply_with_words(
                system,
                buffer,
                0x000F,
                tls,
                &[0, count],
                Some((0, &out[..pos])),
                None,
            );
        }
        Ok(_) => {
            write_static_reply_with_words(
                system,
                buffer,
                0x000F,
                tls,
                &[CTR_EAI_NONAME as u32, 0],
                Some((0, &[])),
                None,
            );
        }
        Err(err) => {
            write_static_reply_with_words(
                system,
                buffer,
                0x000F,
                tls,
                &[err as u32, 0],
                Some((0, &[])),
                None,
            );
        }
    }
}

fn extract_ipv4(raw: &[u8]) -> Option<[u8; 4]> {
    if raw.len() == 4 {
        Some([raw[0], raw[1], raw[2], raw[3]])
    } else if raw.len() >= CTR_SOCKADDR_IN_SIZE && raw[1] as u32 == CTR_AF_INET {
        Some([raw[4], raw[5], raw[6], raw[7]])
    } else {
        None
    }
}

fn get_default_interface_info(soc: &mut SocState) -> InterfaceInfo {
    if let Some(cached) = soc.runtime.cached_interface {
        return cached;
    }
    let ip = UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("8.8.8.8:80")?;
            s.local_addr()
        })
        .ok()
        .and_then(|addr| match addr.ip() {
            IpAddr::V4(v4) if !v4.is_unspecified() => Some(v4.octets()),
            _ => None,
        })
        .unwrap_or([127, 0, 0, 1]);

    let (netmask, broadcast) = if ip[0] == 127 {
        ([255, 0, 0, 0], [127, 255, 255, 255])
    } else {
        ([255, 255, 255, 0], [ip[0], ip[1], ip[2], 255])
    };
    let info = InterfaceInfo {
        address: ip,
        netmask,
        broadcast,
    };
    soc.runtime.cached_interface = Some(info);
    info
}

fn get_network_opt_impl(
    system: &mut System,
    level: u32,
    optname: u32,
    optlen: usize,
) -> (i32, Vec<u8>) {
    if level != CTR_SOL_CONFIG {
        return (SOC_ERR_INVALID_ENUM_VALUE, Vec::new());
    }
    match optname {
        NETOPT_MAC_ADDRESS => {
            let mac = crate::services::cfg::console_mac(system.config.console_id);
            let mut out = vec![0u8; optlen];
            let n = out.len().min(6);
            out[..n].copy_from_slice(&mac[..n]);
            (0, out)
        }
        NETOPT_IP_INFO => {
            let info = get_default_interface_info(&mut system.services.soc);
            let mut raw = [0u8; 12];
            raw[0..4].copy_from_slice(&info.address);
            raw[4..8].copy_from_slice(&info.netmask);
            raw[8..12].copy_from_slice(&info.broadcast);
            let mut out = vec![0u8; optlen];
            let n = out.len().min(12);
            out[..n].copy_from_slice(&raw[..n]);
            (0, out)
        }
        NETOPT_IP_MTU => {
            let mut out = vec![0u8; optlen];
            let raw = 1500u32.to_le_bytes();
            let n = out.len().min(4);
            out[..n].copy_from_slice(&raw[..n]);
            (0, out)
        }
        NETOPT_DNS_TABLE => (0, vec![0u8; optlen]),
        _ => (SOC_ERR_INVALID_ENUM_VALUE, Vec::new()),
    }
}

fn translate_io_error(err: &io::Error) -> i32 {
    if let Some(raw) = err.raw_os_error() {
        #[cfg(target_os = "linux")]
        match raw {
            11 => return CTR_EAGAIN,
            89 => return CTR_EDESTADDRREQ,
            90 => return CTR_EMSGSIZE,
            92 => return CTR_ENOPROTOOPT,
            105 => return CTR_ENOBUFS,
            106 => return CTR_EISCONN,
            115 => return CTR_EINPROGRESS,
            _ => {}
        }
        #[cfg(target_os = "android")]
        match raw {
            11 => return CTR_EAGAIN,
            89 => return CTR_EDESTADDRREQ,
            90 => return CTR_EMSGSIZE,
            92 => return CTR_ENOPROTOOPT,
            105 => return CTR_ENOBUFS,
            106 => return CTR_EISCONN,
            115 => return CTR_EINPROGRESS,
            _ => {}
        }
        #[cfg(target_os = "macos")]
        match raw {
            35 => return CTR_EAGAIN,
            36 => return CTR_EINPROGRESS,
            39 => return CTR_EDESTADDRREQ,
            40 => return CTR_EMSGSIZE,
            42 => return CTR_ENOPROTOOPT,
            55 => return CTR_ENOBUFS,
            56 => return CTR_EISCONN,
            _ => {}
        }
        #[cfg(target_os = "windows")]
        match raw {
            10035 => return CTR_EAGAIN,
            10036 => return CTR_EINPROGRESS,
            10039 => return CTR_EDESTADDRREQ,
            10040 => return CTR_EMSGSIZE,
            10042 => return CTR_ENOPROTOOPT,
            10055 => return CTR_ENOBUFS,
            10056 => return CTR_EISCONN,
            _ => {}
        }
        let _ = raw;
    }

    match err.kind() {
        io::ErrorKind::WouldBlock => CTR_EAGAIN,
        io::ErrorKind::PermissionDenied => CTR_EACCES,
        io::ErrorKind::AddrInUse => CTR_EADDRINUSE,
        io::ErrorKind::AddrNotAvailable => CTR_EADDRNOTAVAIL,
        io::ErrorKind::ConnectionAborted => CTR_ECONNABORTED,
        io::ErrorKind::ConnectionRefused => CTR_ECONNREFUSED,
        io::ErrorKind::ConnectionReset => CTR_ECONNRESET,
        io::ErrorKind::NotConnected => CTR_ENOTCONN,
        io::ErrorKind::BrokenPipe => CTR_EPIPE,
        io::ErrorKind::TimedOut => CTR_ETIMEDOUT,
        io::ErrorKind::Interrupted => CTR_EINTR,
        io::ErrorKind::InvalidInput => CTR_EINVAL,
        io::ErrorKind::Unsupported => CTR_EOPNOTSUPP,
        io::ErrorKind::HostUnreachable => CTR_EHOSTUNREACH,
        io::ErrorKind::NetworkUnreachable => CTR_ENETUNREACH,
        io::ErrorKind::NetworkDown => CTR_ENETDOWN,
        _ => CTR_EINVAL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryRegion, MemoryState, Permission};
    use crate::services::tests::system_with_thread;
    use crate::services::{handle_request, Target};
    use zakuro_common::memory_map::TLS_IPC_STATIC_BUFFERS;

    fn setup_mem(system: &mut System) -> u32 {
        let page = system.memory.phys.allocate(MemoryRegion::Application, 0x10_000).unwrap();
        system
            .memory
            .map(0x0800_0000, page.addr, 0x10_000, Permission::RW, MemoryState::Private);
        0x0800_0000
    }

    fn set_static_slot(system: &mut System, tls: VAddr, id: u32, size: u32, addr: VAddr) {
        let base = tls + TLS_IPC_STATIC_BUFFERS + id * 8;
        system
            .memory
            .write_bytes(base, &Descriptor::static_buffer(size, id).to_le_bytes());
        system.memory.write_bytes(base + 4, &addr.to_le_bytes());
    }

    fn call_soc(system: &mut System, buffer: &CommandBuffer, words: &[u32]) -> u32 {
        for (i, &w) in words.iter().enumerate() {
            buffer.set(&mut system.memory, i as u32, w);
        }
        handle_request(system, Target::service("soc:U".into(), 0));
        buffer.get(&mut system.memory, 1)
    }

    fn init_soc(system: &mut System, buffer: &CommandBuffer) -> u32 {
        call_soc(system, buffer, &[0x0001_0044, 0x1_0000, 0x20, 0, Descriptor::handles(1), 0])
    }

    #[test]
    fn lifecycle_init_double_init_and_shutdown() {
        let (mut sys, buf) = system_with_thread();
        // Socket before InitializeSockets -> SOC_NOT_INITIALIZED.
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0002_00C2, CTR_AF_INET, CTR_SOCK_DGRAM, 0, 0x20, 0]),
            errors::SOC_NOT_INITIALIZED.0
        );
        assert_eq!(init_soc(&mut sys, &buf), 0);
        // Second init -> SOC_ALREADY_INITIALIZED.
        assert_eq!(init_soc(&mut sys, &buf), errors::SOC_ALREADY_INITIALIZED.0);

        // Open a socket, mark global, then ShutdownSockets clears it cleanly.
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0002_00C2, CTR_AF_INET, CTR_SOCK_DGRAM, 0, 0x20, 0]),
            0
        );
        let fd = buf.get(&mut sys.memory, 2);
        assert!(fd >= 1);
        assert_eq!(call_soc(&mut sys, &buf, &[0x0023_0040, fd]), 0);
        assert!(sys.services.soc.sockets_meta[&fd].is_global);

        assert_eq!(call_soc(&mut sys, &buf, &[0x0019_0000]), 0);
        assert!(sys.services.soc.sockets_meta.is_empty());
        assert_eq!(init_soc(&mut sys, &buf), 0);
    }

    #[test]
    fn udp_loopback_bind_send_poll_peek_recv_and_send_multiple() {
        let (mut sys, buf) = system_with_thread();
        let base = setup_mem(&mut sys);
        let tls = sys.kernel.current().unwrap().tls;
        assert_eq!(init_soc(&mut sys, &buf), 0);

        // Create two UDP sockets.
        assert_eq!(call_soc(&mut sys, &buf, &[0x0002_00C2, 2, 2, 0, 0x20, 0]), 0);
        let fd_rx = buf.get(&mut sys.memory, 2);
        assert_eq!(call_soc(&mut sys, &buf, &[0x0002_00C2, 2, 2, 0, 0x20, 0]), 0);
        let fd_tx = buf.get(&mut sys.memory, 2);

        // Bind fd_rx to 127.0.0.1:0.
        let bind_sa = encode_sockaddr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
        sys.memory.write_bytes(base, &bind_sa);
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0005_0084, fd_rx, 8, 0x20, 0, Descriptor::static_buffer(8, 0), base]),
            0
        );
        assert_eq!(buf.get(&mut sys.memory, 2) as i32, 0);

        // Read back assigned port via GetSockName.
        set_static_slot(&mut sys, tls, 0, 28, base + 0x100);
        assert_eq!(call_soc(&mut sys, &buf, &[0x0017_0082, fd_rx, 8, 0x20, 0]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2) as i32, 0);
        let mut rx_sa_bytes = [0u8; 8];
        sys.memory.read_bytes(base + 0x100, &mut rx_sa_bytes);
        let rx_sa = decode_sockaddr(&rx_sa_bytes).unwrap();
        assert_ne!(rx_sa.port(), 0);

        // Set fd_rx non-blocking via Fcntl and verify -EAGAIN on empty RecvFrom.
        assert_eq!(call_soc(&mut sys, &buf, &[0x0013_00C2, fd_rx, CTR_F_GETFL, 0, 0x20, 0]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), 0);
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0013_00C2, fd_rx, CTR_F_SETFL, CTR_O_NONBLOCK, 0x20, 0]),
            0
        );
        assert_eq!(call_soc(&mut sys, &buf, &[0x0013_00C2, fd_rx, CTR_F_GETFL, 0, 0x20, 0]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), CTR_O_NONBLOCK);

        set_static_slot(&mut sys, tls, 0, 256, base + 0x200);
        set_static_slot(&mut sys, tls, 1, 28, base + 0x400);
        assert_eq!(call_soc(&mut sys, &buf, &[0x0008_0102, fd_rx, 64, 0, 8, 0x20, 0]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2) as i32, CTR_EAGAIN);
        assert_eq!(buf.get(&mut sys.memory, 3), 0);

        // Poll timeout=0 sees writable fd_tx but not readable fd_rx.
        let mut pfd = [0u8; 24];
        pfd[0..4].copy_from_slice(&fd_rx.to_le_bytes());
        pfd[4..8].copy_from_slice(&CTR_POLLRDNORM.to_le_bytes());
        pfd[12..16].copy_from_slice(&fd_tx.to_le_bytes());
        pfd[16..20].copy_from_slice(&CTR_POLLWRBAND.to_le_bytes()); // tests libctru POLLOUT bug
        sys.memory.write_bytes(base + 0x600, &pfd);
        set_static_slot(&mut sys, tls, 0, 24, base + 0x700);
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0014_0084, 2, 0, 0x20, 0, Descriptor::static_buffer(24, 0), base + 0x600]),
            0
        );
        assert_eq!(buf.get(&mut sys.memory, 2), 1);
        let mut pf_out = [0u8; 24];
        sys.memory.read_bytes(base + 0x700, &mut pf_out);
        assert_eq!(u32::from_le_bytes(pf_out[8..12].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(pf_out[20..24].try_into().unwrap()), CTR_POLLWRBAND);

        // SendToOther from fd_tx to fd_rx.
        sys.memory.write_bytes(base + 0x800, &rx_sa_bytes);
        sys.memory.write_bytes(base + 0x900, b"PRUDP_HELLO");
        assert_eq!(
            call_soc(
                &mut sys,
                &buf,
                &[
                    0x0009_0106,
                    fd_tx,
                    11,
                    0,
                    8,
                    0x20,
                    0,
                    Descriptor::static_buffer(8, 0),
                    base + 0x800,
                    (11 << 4) | 0xA,
                    base + 0x900
                ]
            ),
            0
        );
        assert_eq!(buf.get(&mut sys.memory, 2), 11);

        // Poll sees fd_rx readable, MSG_PEEK keeps payload queued, RecvFromOther pops it.
        pfd[16..20].copy_from_slice(&0u32.to_le_bytes());
        sys.memory.write_bytes(base + 0x600, &pfd);
        set_static_slot(&mut sys, tls, 0, 24, base + 0x700);
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0014_0084, 1, 0, 0x20, 0, Descriptor::static_buffer(12, 0), base + 0x600]),
            0
        );
        assert_eq!(buf.get(&mut sys.memory, 2), 1);

        set_static_slot(&mut sys, tls, 0, 256, base + 0x200);
        set_static_slot(&mut sys, tls, 1, 28, base + 0x400);
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0008_0102, fd_rx, 64, CTR_MSG_PEEK, 8, 0x20, 0]),
            0
        );
        assert_eq!(buf.get(&mut sys.memory, 2), 11);

        set_static_slot(&mut sys, tls, 0, 28, base + 0x400);
        assert_eq!(
            call_soc(
                &mut sys,
                &buf,
                &[0x0007_0104, fd_rx, 64, 0, 8, 0x20, 0, (64 << 4) | 0xC, base + 0xA00]
            ),
            0
        );
        assert_eq!(buf.get(&mut sys.memory, 2), 11);
        let mut payload = [0u8; 11];
        sys.memory.read_bytes(base + 0xA00, &mut payload);
        assert_eq!(&payload, b"PRUDP_HELLO");

        // SendToMultiple delivers cleanly to repeated destination entries.
        let mut two_addrs = [0u8; 16];
        two_addrs[0..8].copy_from_slice(&rx_sa_bytes);
        two_addrs[8..16].copy_from_slice(&rx_sa_bytes);
        sys.memory.write_bytes(base + 0x800, &two_addrs);
        sys.memory.write_bytes(base + 0x900, b"MULTI");
        assert_eq!(
            call_soc(
                &mut sys,
                &buf,
                &[
                    0x0020_0146,
                    fd_tx,
                    5,
                    0,
                    8,
                    16,
                    0x20,
                    0,
                    Descriptor::static_buffer(5, 0),
                    base + 0x900,
                    Descriptor::static_buffer(16, 1),
                    base + 0x800
                ]
            ),
            0
        );
        assert_eq!(buf.get(&mut sys.memory, 2), 5);
        for _ in 0..2 {
            set_static_slot(&mut sys, tls, 0, 256, base + 0x200);
            set_static_slot(&mut sys, tls, 1, 28, base + 0x400);
            assert_eq!(call_soc(&mut sys, &buf, &[0x0008_0102, fd_rx, 64, 0, 8, 0x20, 0]), 0);
            assert_eq!(buf.get(&mut sys.memory, 2), 5);
        }

        assert_eq!(call_soc(&mut sys, &buf, &[0x000B_0042, fd_rx, 0x20, 0]), 0);
        assert_eq!(call_soc(&mut sys, &buf, &[0x000B_0042, fd_tx, 0x20, 0]), 0);
    }

    #[test]
    fn tcp_loopback_listen_nonblocking_connect_accept_and_shutdown() {
        let (mut sys, buf) = system_with_thread();
        let base = setup_mem(&mut sys);
        let tls = sys.kernel.current().unwrap().tls;
        assert_eq!(init_soc(&mut sys, &buf), 0);

        assert_eq!(call_soc(&mut sys, &buf, &[0x0002_00C2, 2, CTR_SOCK_STREAM, 0, 0x20, 0]), 0);
        let srv_fd = buf.get(&mut sys.memory, 2);
        assert_eq!(call_soc(&mut sys, &buf, &[0x0002_00C2, 2, CTR_SOCK_STREAM, 0, 0x20, 0]), 0);
        let cli_fd = buf.get(&mut sys.memory, 2);

        let bind_sa = encode_sockaddr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
        sys.memory.write_bytes(base, &bind_sa);
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0005_0084, srv_fd, 8, 0x20, 0, Descriptor::static_buffer(8, 0), base]),
            0
        );
        assert_eq!(call_soc(&mut sys, &buf, &[0x0003_0082, srv_fd, 4, 0x20, 0]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), 0);

        set_static_slot(&mut sys, tls, 0, 28, base + 0x100);
        assert_eq!(call_soc(&mut sys, &buf, &[0x0017_0082, srv_fd, 8, 0x20, 0]), 0);
        let mut srv_sa = [0u8; 8];
        sys.memory.read_bytes(base + 0x100, &mut srv_sa);

        // Non-blocking connect returns -EINPROGRESS (-26).
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0013_00C2, cli_fd, CTR_F_SETFL, CTR_O_NONBLOCK, 0x20, 0]),
            0
        );
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0013_00C2, srv_fd, CTR_F_SETFL, CTR_O_NONBLOCK, 0x20, 0]),
            0
        );
        sys.memory.write_bytes(base + 0x200, &srv_sa);
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0006_0084, cli_fd, 8, 0x20, 0, Descriptor::static_buffer(8, 0), base + 0x200]),
            0
        );
        assert_eq!(buf.get(&mut sys.memory, 2) as i32, CTR_EINPROGRESS);

        // Wait briefly for loopback connect thread to settle, then Poll + Accept.
        let mut connected = false;
        for _ in 0..50 {
            let mut pfd = [0u8; 12];
            pfd[0..4].copy_from_slice(&cli_fd.to_le_bytes());
            pfd[4..8].copy_from_slice(&CTR_POLLWRNORM.to_le_bytes());
            sys.memory.write_bytes(base + 0x300, &pfd);
            set_static_slot(&mut sys, tls, 0, 12, base + 0x380);
            call_soc(&mut sys, &buf, &[0x0014_0084, 1, 0, 0x20, 0, Descriptor::static_buffer(12, 0), base + 0x300]);
            if buf.get(&mut sys.memory, 2) == 1 {
                connected = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(connected);

        // SO_ERROR is 0 and SO_TYPE is SOCK_STREAM.
        set_static_slot(&mut sys, tls, 0, 4, base + 0x400);
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0011_0102, cli_fd, CTR_SOL_SOCKET, CTR_SO_ERROR as u32, 4, 0x20, 0]),
            0
        );
        let mut opt = [0u8; 4];
        sys.memory.read_bytes(base + 0x400, &mut opt);
        assert_eq!(u32::from_le_bytes(opt), 0);

        set_static_slot(&mut sys, tls, 0, 8, base + 0x450);
        assert_eq!(call_soc(&mut sys, &buf, &[0x0004_0082, srv_fd, 8, 0x20, 0]), 0);
        let acc_fd = buf.get(&mut sys.memory, 2);
        assert!(acc_fd >= 1 && (acc_fd as i32) > 0);

        // Bidirectional exchange: client -> accepted -> client.
        sys.memory.write_bytes(base + 0x500, b"PING");
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x000A_0106, cli_fd, 4, 0, 0, 0x20, 0, Descriptor::static_buffer(4, 0), base + 0x500, Descriptor::static_buffer(0, 1), 0]),
            0
        );
        assert_eq!(buf.get(&mut sys.memory, 2), 4);

        for _ in 0..20 {
            set_static_slot(&mut sys, tls, 0, 64, base + 0x600);
            set_static_slot(&mut sys, tls, 1, 8, base + 0x680);
            call_soc(&mut sys, &buf, &[0x0008_0102, acc_fd, 64, 0, 8, 0x20, 0]);
            if buf.get(&mut sys.memory, 2) == 4 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(buf.get(&mut sys.memory, 2), 4);
        let mut got = [0u8; 4];
        sys.memory.read_bytes(base + 0x600, &mut got);
        assert_eq!(&got, b"PING");

        assert_eq!(call_soc(&mut sys, &buf, &[0x000C_0082, cli_fd, CTR_SHUT_RDWR as u32, 0x20, 0]), 0);
        assert_eq!(call_soc(&mut sys, &buf, &[0x000B_0042, acc_fd, 0x20, 0]), 0);
        assert_eq!(call_soc(&mut sys, &buf, &[0x000B_0042, cli_fd, 0x20, 0]), 0);
        assert_eq!(call_soc(&mut sys, &buf, &[0x000B_0042, srv_fd, 0x20, 0]), 0);
    }

    #[test]
    fn blocking_recvfrom_and_poll_timeout_wake_without_stalling() {
        let mut sys = System::new(crate::Config::default());
        let page = sys.memory.phys.allocate(MemoryRegion::Application, 0x10_000).unwrap();
        sys.memory
            .map(0x0800_0000, page.addr, 0x10_000, Permission::RW, MemoryState::Private);
        let base = 0x0800_0000u32;

        let t0 = sys.kernel.create_thread("waiter", 0x0010_0000, 0x1000_0000, 0, 0x20, 0);
        let t1 = sys.kernel.create_thread("sender", 0x0010_0000, 0x1000_1000, 0, 0x30, 0);
        sys.map_tls_page(t0);
        sys.map_tls_page(t1);
        sys.kernel.current_thread = Some(t0);
        let tls0 = sys.kernel.thread(t0).tls;
        let tls1 = sys.kernel.thread(t1).tls;
        let buf0 = CommandBuffer::new(tls0);
        let buf1 = CommandBuffer::new(tls1);

        assert_eq!(init_soc(&mut sys, &buf0), 0);
        assert_eq!(call_soc(&mut sys, &buf0, &[0x0002_00C2, 2, 2, 0, 0x20, 0]), 0);
        let fd_rx = buf0.get(&mut sys.memory, 2);
        assert_eq!(call_soc(&mut sys, &buf0, &[0x0002_00C2, 2, 2, 0, 0x20, 0]), 0);
        let fd_tx = buf0.get(&mut sys.memory, 2);

        sys.memory
            .write_bytes(base, &encode_sockaddr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)));
        assert_eq!(
            call_soc(&mut sys, &buf0, &[0x0005_0084, fd_rx, 8, 0x20, 0, Descriptor::static_buffer(8, 0), base]),
            0
        );
        set_static_slot(&mut sys, tls0, 0, 28, base + 0x100);
        assert_eq!(call_soc(&mut sys, &buf0, &[0x0017_0082, fd_rx, 8, 0x20, 0]), 0);
        let mut rx_sa = [0u8; 8];
        sys.memory.read_bytes(base + 0x100, &mut rx_sa);

        // Thread 0 calls blocking RecvFrom (empty UDP -> parks Thread 0 in WaitSync).
        set_static_slot(&mut sys, tls0, 0, 64, base + 0x200);
        set_static_slot(&mut sys, tls0, 1, 28, base + 0x300);
        call_soc(&mut sys, &buf0, &[0x0008_0102, fd_rx, 64, 0, 8, 0x20, 0]);
        assert_eq!(sys.kernel.thread(t0).status, ThreadStatus::WaitSync);
        assert!(sys.services.soc.has_pending_ops());

        // Thread 1 remains runnable and sends a UDP packet.
        sys.kernel.current_thread = Some(t1);
        let _ = buf1;
        sys.memory.write_bytes(base + 0x400, &rx_sa);
        sys.memory.write_bytes(base + 0x500, b"WAKEUP");
        assert_eq!(
            call_soc(
                &mut sys,
                &buf1,
                &[
                    0x000A_0106,
                    fd_tx,
                    6,
                    0,
                    8,
                    0x20,
                    0,
                    Descriptor::static_buffer(6, 0),
                    base + 0x500,
                    Descriptor::static_buffer(8, 1),
                    base + 0x400
                ]
            ),
            0
        );
        assert_eq!(buf1.get(&mut sys.memory, 2), 6);

        // Drive soc::tick + scheduler; Thread 0 wakes with r0 == 0 and "WAKEUP".
        sys.cpu.cycles += crate::CYCLES_PER_AUDIO_FRAME;
        tick(&mut sys);
        let now = sys.cpu.cycles;
        sys.kernel.schedule(&mut sys.cpu, now);
        assert_eq!(sys.kernel.thread(t0).status, ThreadStatus::Running);
        sys.apply_wait_result();
        assert_eq!(sys.cpu.regs[0], 0);
        assert_eq!(buf0.get(&mut sys.memory, 2), 6);
        let mut wake_bytes = [0u8; 6];
        sys.memory.read_bytes(base + 0x200, &mut wake_bytes);
        assert_eq!(&wake_bytes, b"WAKEUP");

        // Short Poll timeout (10ms) wakes cleanly with ready == 0.
        let mut pfd = [0u8; 12];
        pfd[0..4].copy_from_slice(&fd_rx.to_le_bytes());
        pfd[4..8].copy_from_slice(&CTR_POLLRDNORM.to_le_bytes());
        sys.memory.write_bytes(base + 0x600, &pfd);
        set_static_slot(&mut sys, tls0, 0, 12, base + 0x700);
        call_soc(
            &mut sys,
            &buf0,
            &[0x0014_0084, 1, 10, 0x20, 0, Descriptor::static_buffer(12, 0), base + 0x600],
        );
        assert_eq!(sys.kernel.thread(t0).status, ThreadStatus::WaitSync);
        sys.cpu.cycles += nanos_to_ticks(12_000_000);
        tick(&mut sys);
        let now = sys.cpu.cycles;
        sys.kernel.schedule(&mut sys.cpu, now);
        assert_eq!(sys.kernel.thread(t0).status, ThreadStatus::Running);
        assert_eq!(buf0.get(&mut sys.memory, 2), 0);
    }

    #[test]
    fn dns_network_opt_and_savestate_lost_socket() {
        let (mut sys, buf) = system_with_thread();
        let base = setup_mem(&mut sys);
        let tls = sys.kernel.current().unwrap().tls;
        assert_eq!(init_soc(&mut sys, &buf), 0);

        // GetHostByName fast path: IP literal, localhost, dns_override.
        sys.services
            .soc
            .dns_overrides
            .insert("nasc.pretendo.cc".into(), [198, 51, 100, 42]);
        for (query, expected) in [
            ("127.0.0.1", [127, 0, 0, 1]),
            ("localhost", [127, 0, 0, 1]),
            ("nasc.pretendo.cc", [198, 51, 100, 42]),
        ] {
            let mut name_buf = query.as_bytes().to_vec();
            name_buf.push(0);
            sys.memory.write_bytes(base, &name_buf);
            set_static_slot(&mut sys, tls, 0, HOSTBYNAME_DATA_SIZE as u32, base + 0x1000);
            assert_eq!(
                call_soc(
                    &mut sys,
                    &buf,
                    &[
                        0x000D_0082,
                        name_buf.len() as u32,
                        HOSTBYNAME_DATA_SIZE as u32,
                        Descriptor::static_buffer(name_buf.len() as u32, 0),
                        base
                    ]
                ),
                0
            );
            assert_eq!(buf.get(&mut sys.memory, 2), 0);
            let mut out = vec![0u8; HOSTBYNAME_DATA_SIZE];
            sys.memory.read_bytes(base + 0x1000, &mut out);
            let count = u16::from_le_bytes(out[4..6].try_into().unwrap());
            assert_eq!(count, 1);
            let ip_off = 8 + 256 + MAX_HOST_ENTRIES * 256;
            assert_eq!(&out[ip_off..ip_off + 4], &expected);
        }

        // GetHostId & GetNetworkOpt (MAC, IP_INFO, MTU).
        assert_eq!(call_soc(&mut sys, &buf, &[0x0016_0000]), 0);
        let host_id = buf.get(&mut sys.memory, 2).to_le_bytes();
        assert_ne!(host_id, [0, 0, 0, 0]);

        set_static_slot(&mut sys, tls, 0, 6, base + 0x3000);
        assert_eq!(call_soc(&mut sys, &buf, &[0x001A_00C0, CTR_SOL_CONFIG, NETOPT_MAC_ADDRESS, 6]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), 0);
        assert_eq!(buf.get(&mut sys.memory, 3), 6);
        let mut mac = [0u8; 6];
        sys.memory.read_bytes(base + 0x3000, &mut mac);
        assert_eq!(mac, crate::services::cfg::console_mac(sys.config.console_id));

        set_static_slot(&mut sys, tls, 0, 4, base + 0x3020);
        assert_eq!(call_soc(&mut sys, &buf, &[0x001A_00C0, CTR_SOL_CONFIG, NETOPT_IP_MTU, 4]), 0);
        let mut mtu = [0u8; 4];
        sys.memory.read_bytes(base + 0x3020, &mut mtu);
        assert_eq!(u32::from_le_bytes(mtu), 1500);

        // Savestate with an active socket produces a lost socket returning POLLERR | POLLHUP.
        assert_eq!(call_soc(&mut sys, &buf, &[0x0002_00C2, 2, 2, 0, 0x20, 0]), 0);
        let fd = buf.get(&mut sys.memory, 2);
        let state = sys.save_state().unwrap();
        sys.load_state(&state).unwrap();

        let mut pfd = [0u8; 12];
        pfd[0..4].copy_from_slice(&fd.to_le_bytes());
        pfd[4..8].copy_from_slice(&CTR_POLLRDNORM.to_le_bytes());
        sys.memory.write_bytes(base + 0x3100, &pfd);
        set_static_slot(&mut sys, tls, 0, 12, base + 0x3200);
        assert_eq!(
            call_soc(&mut sys, &buf, &[0x0014_0084, 1, 0, 0x20, 0, Descriptor::static_buffer(12, 0), base + 0x3100]),
            0
        );
        assert_eq!(buf.get(&mut sys.memory, 2), 1);
        let mut pf_out = [0u8; 12];
        sys.memory.read_bytes(base + 0x3200, &mut pf_out);
        assert_eq!(
            u32::from_le_bytes(pf_out[8..12].try_into().unwrap()),
            CTR_POLLERR | CTR_POLLHUP
        );
        assert_eq!(call_soc(&mut sys, &buf, &[0x000B_0042, fd, 0x20, 0]), 0);
    }
}
