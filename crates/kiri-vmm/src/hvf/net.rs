//! Virtio-NET device (device ID 1) for the hvf backend, in front of the
//! userspace NAT stack in [`crate::usernet`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

pub use crate::usernet::{NetHost, parse_mac, spawn_net_worker};
use crate::usernet::{GuestLink, RxFrame};

use super::mem::GuestMemory;
use super::virtio::{
    Desc, ExitGuard, VIRTIO_F_VERSION_1, VRING_DESC_F_WRITE, VirtQueue, VirtioDevice, VirtioMmio,
};

const VIRTIO_NET_F_CSUM: u64 = 1 << 0;
const VIRTIO_NET_F_GUEST_CSUM: u64 = 1 << 1;
const VIRTIO_NET_F_MAC: u64 = 1 << 5;
const VIRTIO_NET_F_GUEST_TSO4: u64 = 1 << 7;
const VIRTIO_NET_F_HOST_TSO4: u64 = 1 << 11;
const VIRTIO_NET_F_STATUS: u64 = 1 << 16;
const VIRTIO_NET_S_LINK_UP: u16 = 1;
const NET_HDR_LEN: usize = 12;
const NET_QUEUE_MAX: u16 = 1024;
const MAX_RX_BATCH: usize = 256;
/// Max guest TX chain: 12-byte virtio_net_hdr + 14-byte Ethernet (+ 4-byte optional VLAN) + 65,535-byte IPv4 TSO4.
const MAX_NET_TX_BYTES: usize = NET_HDR_LEN + 65_535 + 18;
/// Flush TX batches once accumulated slab reaches 1 MiB or 256 frames so a
/// malicious guest ring burst can never grow host memory without bound.
const MAX_TX_SLAB_BYTES: usize = 1024 * 1024;
const MAX_TX_BATCH_FRAMES: usize = 256;

fn net_offload_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("KIRI_NET_OFFLOAD").as_deref() != Ok("0"))
}

fn net_device_features(offload: bool) -> u64 {
    let base = VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS;
    if offload {
        base | VIRTIO_NET_F_CSUM
            | VIRTIO_NET_F_GUEST_CSUM
            | VIRTIO_NET_F_HOST_TSO4
            | VIRTIO_NET_F_GUEST_TSO4
    } else {
        base
    }
}

pub struct VirtioNet {
    mac: [u8; 6],
    host: Arc<NetHost>,
    chain: Vec<Desc>,
    rx_batch: VecDeque<RxFrame>,
    tx_slab: Vec<u8>,
    tx_ranges: Vec<(usize, usize)>,
}

impl VirtioNet {
    pub fn new(mac: [u8; 6], host: Arc<NetHost>) -> Self {
        Self {
            mac,
            host,
            chain: Vec::with_capacity(32),
            rx_batch: VecDeque::with_capacity(64),
            tx_slab: Vec::with_capacity(65_536),
            tx_ranges: Vec::with_capacity(64),
        }
    }
}

impl VirtioDevice for VirtioNet {
    fn device_id(&self) -> u32 {
        1
    }

    fn device_features(&self) -> u64 {
        net_device_features(net_offload_enabled())
    }

    fn num_queues(&self) -> usize {
        // 0 = rx, 1 = tx
        2
    }

    fn queue_max(&self) -> u16 {
        NET_QUEUE_MAX
    }

    fn set_driver_features(&mut self, features: u64) {
        let guest_csum = (features & VIRTIO_NET_F_GUEST_CSUM) != 0;
        let guest_tso4 = guest_csum && (features & VIRTIO_NET_F_GUEST_TSO4) != 0;
        self.host.set_rx_offload(guest_csum, guest_tso4);
    }

    fn reset(&mut self) {
        self.rx_batch.clear();
        self.tx_slab.clear();
        self.tx_ranges.clear();
        self.host.reset();
    }

    fn has_immediate_rx(&self) -> bool {
        self.host.has_rx()
    }

    fn on_pending_rx_after_tx(&self) {
        self.host.wake();
    }

    fn read_config(&self, offset: u64, size: usize) -> u64 {
        let mut cfg = [0u8; 8];
        cfg[0..6].copy_from_slice(&self.mac);
        cfg[6..8].copy_from_slice(&VIRTIO_NET_S_LINK_UP.to_le_bytes());
        let off = offset as usize;
        let mut val = 0u64;
        for i in 0..size.min(8) {
            if let Some(&b) = cfg.get(off + i) {
                val |= (b as u64) << (i * 8);
            }
        }
        val
    }

    fn handle_queue(&mut self, queue_idx: usize, q: &mut VirtQueue, mem: &GuestMemory) -> bool {
        let mut signaled = false;
        match queue_idx {
            // Queue 0: RX (host -> guest)
            0 => {
                // Check guest RX ring availability BEFORE popping from `host.rx_frames`
                // so an empty ring never touches `host.state`, never falsely signals
                // backpressure release, and never self-wakes `kiri-net-io` into a spin.
                let mut avail_left = q.avail_count(mem);
                if avail_left == 0 {
                    return false;
                }
                let mut was_backpressured = 0u8;
                while avail_left > 0 {
                    if self.rx_batch.is_empty() {
                        let want = avail_left.min(MAX_RX_BATCH);
                        was_backpressured |= self.host.pop_rx_batch(&mut self.rx_batch, want);
                        if self.rx_batch.is_empty() {
                            break;
                        }
                    }
                    let Some(head) = q.pop_avail(mem) else {
                        break;
                    };
                    avail_left -= 1;
                    q.collect_chain_into(mem, head, &mut self.chain);
                    let chain_cap: usize = self
                        .chain
                        .iter()
                        .filter(|d| d.flags & VRING_DESC_F_WRITE != 0)
                        .map(|d| d.len as usize)
                        .sum();
                    let Some(frame) = self.rx_batch.pop_front() else {
                        break;
                    };
                    let needed = NET_HDR_LEN + frame.data.len();
                    if chain_cap < needed {
                        // Retire an unusable/undersized descriptor with length 0 and keep
                        // `frame` for the next properly sized descriptor in the ring.
                        q.push_used(mem, head, 0);
                        signaled = true;
                        self.rx_batch.push_front(frame);
                        continue;
                    }
                    let (written, ok) =
                        super::virtio::write_chain_two_checked(&self.chain, mem, &frame.hdr, &frame.data);
                    q.push_used(mem, head, if ok { written } else { 0 });
                    signaled = true;
                }
                let released_backpressure = self
                    .host
                    .finish_rx_batch(&mut self.rx_batch, if signaled { was_backpressured } else { 0 });
                if released_backpressure {
                    // Wake NAT worker ONLY when delivering frames actually cleared RX cap
                    // backpressure, never when frames were merely unpopped onto an empty ring.
                    self.host.wake();
                }
            }
            // Queue 1: TX (guest -> host)
            1 => {
                // Bound descriptors drained per kick to the ring size so a bogus
                // `avail.idx` jump cannot loop indefinitely or exhaust host memory.
                let max_descs = q.avail_count(mem);
                let mut wake_worker = false;
                self.tx_slab.clear();
                self.tx_ranges.clear();
                for _ in 0..max_descs {
                    let Some(head) = q.pop_avail(mem) else {
                        break;
                    };
                    q.collect_chain_into(mem, head, &mut self.chain);
                    let range = super::virtio::read_chain_append_bounded(
                        &self.chain,
                        mem,
                        MAX_NET_TX_BYTES,
                        false,
                        &mut self.tx_slab,
                    );
                    q.push_used(mem, head, 0);
                    signaled = true;
                    if let Some((start, end)) = range
                        && end - start > NET_HDR_LEN
                    {
                        self.tx_ranges.push((start + NET_HDR_LEN, end));
                    }
                    if self.tx_slab.len() >= MAX_TX_SLAB_BYTES || self.tx_ranges.len() >= MAX_TX_BATCH_FRAMES {
                        wake_worker |= self.host.from_guest_batch(&self.tx_slab, &self.tx_ranges);
                        self.tx_slab.clear();
                        self.tx_ranges.clear();
                    }
                }
                if !self.tx_ranges.is_empty() {
                    wake_worker |= self.host.from_guest_batch(&self.tx_slab, &self.tx_ranges);
                    self.tx_slab.clear();
                    self.tx_ranges.clear();
                }
                if wake_worker {
                    self.host.wake();
                }
                if self.tx_slab.capacity() > 2 * MAX_TX_SLAB_BYTES {
                    self.tx_slab = Vec::with_capacity(65_536);
                }
            }
            _ => {}
        }
        signaled
    }
}

/// The virtio device as the NAT worker's [`GuestLink`]: frames reach the
/// guest through its receive queue.
pub struct VirtioLink {
    mmio: Arc<Mutex<VirtioMmio<VirtioNet>>>,
    _exit_guard: Option<ExitGuard>,
}

impl VirtioLink {
    pub(super) fn new(mmio: Arc<Mutex<VirtioMmio<VirtioNet>>>, exit_guard: Option<ExitGuard>) -> Self {
        Self { mmio, _exit_guard: exit_guard }
    }
}

impl GuestLink for VirtioLink {
    fn deliver(&mut self, _host: &NetHost) {
        self.mmio.lock().unwrap_or_else(|e| e.into_inner()).try_deliver_rx();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hvf::virtio::{VRING_DESC_F_NEXT, write_chain_two_checked};
    use std::os::fd::AsRawFd;

    #[test]
    fn virtio_net_offload_negotiation_split_header_write_and_undersized_rx_guard() {
        let mac = [0x02, 0x00, 0x00, 0x00, 0x00, 0x02];
        let (host, wake_r) = NetHost::new(mac, true, None).unwrap();
        let mut net = VirtioNet::new(mac, Arc::clone(&host));
        assert_eq!(net.queue_max(), 1024);

        // Verify offload feature mask both enabled and disabled (works even when KIRI_NET_OFFLOAD=0).
        let on = net_device_features(true);
        let off = net_device_features(false);
        assert!(on & VIRTIO_NET_F_CSUM != 0);
        assert!(on & VIRTIO_NET_F_GUEST_CSUM != 0);
        assert!(on & VIRTIO_NET_F_HOST_TSO4 != 0);
        assert!(on & VIRTIO_NET_F_GUEST_TSO4 != 0);
        assert_eq!(off & (VIRTIO_NET_F_CSUM | VIRTIO_NET_F_GUEST_CSUM | VIRTIO_NET_F_HOST_TSO4 | VIRTIO_NET_F_GUEST_TSO4), 0);

        // Negotiating GUEST_CSUM | GUEST_TSO4 enables offload; reset disables it.
        assert_eq!(host.rx_offload(), (false, false));
        net.set_driver_features(VIRTIO_NET_F_GUEST_CSUM | VIRTIO_NET_F_GUEST_TSO4);
        assert_eq!(host.rx_offload(), (true, true));
        net.set_driver_features(VIRTIO_NET_F_GUEST_TSO4); // TSO4 without GUEST_CSUM stays off
        assert_eq!(host.rx_offload(), (false, false));
        net.set_driver_features(VIRTIO_NET_F_GUEST_CSUM | VIRTIO_NET_F_GUEST_TSO4);
        assert_eq!(host.rx_offload(), (true, true));
        net.reset();
        assert_eq!(host.rx_offload(), (false, false));
        // Drain wake byte written by reset().
        let mut drain = [0u8; 64];
        while unsafe { libc::read(wake_r.as_raw_fd(), drain.as_mut_ptr().cast(), drain.len()) } > 0 {}

        // Verify `write_chain_two_checked` writes split (12-byte hdr, payload) across
        // two separate descriptors (matching Linux `add_recvbuf_big` sg[0]/sg[1] layout).
        let mem = GuestMemory::new_for_test(128 * 1024);
        let base = super::super::mem::RAM_BASE;
        let chain = [
            Desc { addr: base + 0x1000, len: 12, flags: VRING_DESC_F_WRITE | VRING_DESC_F_NEXT, next: 1 },
            Desc { addr: base + 0x2000, len: 128, flags: VRING_DESC_F_WRITE, next: 0 },
        ];
        let hdr = [1u8, 1, 54, 0, 0xb4, 0x05, 34, 0, 16, 0, 0, 0];
        let payload = vec![0xab; 64];
        let (written, ok) = write_chain_two_checked(&chain, &mem, &hdr, &payload);
        assert!(ok);
        assert_eq!(written, 76);
        let mut got_hdr = [0u8; 12];
        let mut got_pay = vec![0u8; 64];
        mem.read_bytes(base + 0x1000, &mut got_hdr).unwrap();
        mem.read_bytes(base + 0x2000, &mut got_pay).unwrap();
        assert_eq!(got_hdr, hdr);
        assert_eq!(got_pay, payload);

        // 1. Empty guest RX ring with queued frames (even at RX_DATA_CAP) must NOT wake worker.
        let desc_addr = base + 0x4000;
        let avail_addr = base + 0x5000;
        let used_addr = base + 0x6000;
        let mut q = VirtQueue::new_for_test(8, desc_addr, avail_addr, used_addr);
        host.unpop_rx(RxFrame::plain(vec![0x11; 100]));
        assert!(!net.handle_queue(0, &mut q, &mem), "empty RX ring must not signal");
        let n_wake = unsafe { libc::read(wake_r.as_raw_fd(), drain.as_mut_ptr().cast(), drain.len()) };
        assert!(n_wake <= 0, "empty RX ring must NEVER wake kiri-net-io into a busy-spin");
        assert!(host.has_rx(), "undelivered frame must remain queued");

        // 2. Undersized 40B descriptor followed by a 2048B descriptor: retires the 40B
        //    descriptor with len=0 and delivers the 100B frame intact into the 2048B descriptor.
        let buf0 = base + 0x7000;
        let buf1 = base + 0x8000;
        mem.write_bytes(desc_addr, &buf0.to_le_bytes()).unwrap();
        mem.write_u32(desc_addr + 8, 40).unwrap();
        mem.write_u16(desc_addr + 12, VRING_DESC_F_WRITE).unwrap();
        mem.write_u16(desc_addr + 14, 0).unwrap();

        mem.write_bytes(desc_addr + 16, &buf1.to_le_bytes()).unwrap();
        mem.write_u32(desc_addr + 24, 2048).unwrap();
        mem.write_u16(desc_addr + 28, VRING_DESC_F_WRITE).unwrap();
        mem.write_u16(desc_addr + 30, 0).unwrap();

        mem.write_u16(avail_addr + 4, 0).unwrap();
        mem.write_u16(avail_addr + 6, 1).unwrap();
        mem.write_u16(avail_addr + 2, 2).unwrap();

        assert!(net.handle_queue(0, &mut q, &mem));
        assert!(!host.has_rx());
        assert_eq!(mem.read_u16(used_addr + 2).unwrap(), 2);
        assert_eq!(mem.read_u32(used_addr + 4).unwrap(), 0);
        assert_eq!(mem.read_u32(used_addr + 8).unwrap(), 0, "undersized desc 0 must be retired with len=0");
        assert_eq!(mem.read_u32(used_addr + 12).unwrap(), 1);
        assert_eq!(mem.read_u32(used_addr + 16).unwrap(), 112, "100B frame + 12B hdr must deliver into desc 1");
        let mut got = vec![0u8; 112];
        mem.read_bytes(buf1, &mut got).unwrap();
        assert_eq!(&got[12..], &[0x11; 100]);

        // 3. Failed guest-memory RX write (invalid GPA in desc 3) must publish used len = 0.
        let bad_gpa = base + 0x1000_0000;
        mem.write_bytes(desc_addr + 32, &buf0.to_le_bytes()).unwrap();
        mem.write_u32(desc_addr + 40, 12).unwrap();
        mem.write_u16(desc_addr + 44, VRING_DESC_F_WRITE | VRING_DESC_F_NEXT).unwrap();
        mem.write_u16(desc_addr + 46, 3).unwrap();
        mem.write_bytes(desc_addr + 48, &bad_gpa.to_le_bytes()).unwrap();
        mem.write_u32(desc_addr + 56, 128).unwrap();
        mem.write_u16(desc_addr + 60, VRING_DESC_F_WRITE).unwrap();
        mem.write_u16(desc_addr + 62, 0).unwrap();
        mem.write_u16(avail_addr + 8, 2).unwrap();
        mem.write_u16(avail_addr + 2, 3).unwrap();
        host.unpop_rx(RxFrame::plain(vec![0x33; 40]));
        assert!(net.handle_queue(0, &mut q, &mem));
        assert_eq!(mem.read_u16(used_addr + 2).unwrap(), 3);
        assert_eq!(mem.read_u32(used_addr + 24).unwrap(), 0, "failed RX write must publish used len = 0");

        // 4. Bogus TX `avail.idx = 8000` on an 8-entry ring processes at most 8 descriptors
        //    and keeps `tx_slab` strictly bounded.
        let tx_desc = base + 0x9000;
        let tx_avail = base + 0xa000;
        let tx_used = base + 0xb000;
        let tx_buf = base + 0xc000;
        for i in 0..8u64 {
            mem.write_bytes(tx_desc + i * 16, &tx_buf.to_le_bytes()).unwrap();
            mem.write_u32(tx_desc + i * 16 + 8, 1024).unwrap();
            mem.write_u16(tx_desc + i * 16 + 12, 0).unwrap();
            mem.write_u16(tx_desc + i * 16 + 14, 0).unwrap();
            mem.write_u16(tx_avail + 4 + i * 2, i as u16).unwrap();
        }
        mem.write_u16(tx_avail + 2, 8000).unwrap();
        let mut tx_q = VirtQueue::new_for_test(8, tx_desc, tx_avail, tx_used);
        assert!(net.handle_queue(1, &mut tx_q, &mem));
        assert_eq!(mem.read_u16(tx_used + 2).unwrap(), 8, "TX drain must clamp to ring size q.num");
        assert!(net.tx_slab.capacity() <= 2 * MAX_TX_SLAB_BYTES);
    }

    #[test]
    fn virtio_net_empty_rx_ring_does_not_busy_spin_worker() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        struct CountingLink {
            net: VirtioNet,
            q: VirtQueue,
            mem: GuestMemory,
            deliveries: Arc<AtomicUsize>,
        }
        impl GuestLink for CountingLink {
            fn deliver(&mut self, _host: &NetHost) {
                self.deliveries.fetch_add(1, Ordering::Relaxed);
                let _ = self.net.handle_queue(0, &mut self.q, &self.mem);
            }
        }

        let mac = [0x02, 0x00, 0x00, 0x00, 0x00, 0x02];
        let (host, wake_r) = NetHost::new(mac, true, None).unwrap();
        // Saturate RX queue past RX_DATA_CAP (1024) with an empty guest RX ring.
        for _ in 0..1030 {
            host.unpop_rx(RxFrame::plain(vec![0x42; 64]));
        }
        let mem = GuestMemory::new_for_test(64 * 1024);
        let base = super::super::mem::RAM_BASE;
        let q = VirtQueue::new_for_test(8, base + 0x1000, base + 0x2000, base + 0x3000);
        let deliveries = Arc::new(AtomicUsize::new(0));
        let link = CountingLink {
            net: VirtioNet::new(mac, Arc::clone(&host)),
            q,
            mem,
            deliveries: Arc::clone(&deliveries),
        };
        let worker = spawn_net_worker(Arc::clone(&host), wake_r, link, false).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        host.shutdown();
        worker.join().unwrap();
        let count = deliveries.load(Ordering::Relaxed);
        assert!(
            count <= 12,
            "empty RX ring must pace at ~50 ms poll timeout, not busy-spin (got {count} deliveries in 200 ms)"
        );
    }
}
