#define _GNU_SOURCE
#include <asm/bootparam.h>
#include <err.h>
#include <fcntl.h>
#include <linux/kvm.h>
#include <linux/virtio_blk.h>
#include <linux/virtio_ring.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define MEMORY (768UL << 20)
#define DISK_AT 0xd0000000UL
#define DISK_IRQ 5
#define MAIL_AT 0xc0000000UL
#define MAIL (1UL << 20)
#define KERNEL_AT 0x1000000UL
#define QUEUE 128
#define SECTOR 512UL
#define BLOCK 4096UL

struct waiting { uint64_t at, size; uint8_t *bytes; };

static uint8_t *memory, *mail, *live, *durable;
static uint64_t disk_size, writes, flushes, cut_at;
static struct waiting *cache;
static size_t cached, room;
static int vm, counting, lying, keep;
static struct { uint32_t feature_page, status, interrupt, size, ready; uint64_t desc, avail, used; uint16_t seen; } disk;

static void *load(const char *path, size_t *size, int kind) {
    int fd = open(path, kind == MAP_SHARED ? O_RDWR : O_RDONLY);
    struct stat about;
    if (fd < 0 || fstat(fd, &about)) err(2, "%s", path);
    uint8_t *bytes = mmap(NULL, about.st_size, PROT_READ | PROT_WRITE, kind, fd, 0);
    if (bytes == MAP_FAILED) err(2, "%s", path);
    close(fd);
    *size = about.st_size;
    return bytes;
}

static void *guest(uint64_t at, uint64_t size) {
    if (at > MEMORY || size > MEMORY - at) errx(2, "the guest pointed outside its memory");
    return memory + at;
}

static void settle(int all) {
    for (size_t i = 0; i < cached; i++) {
        for (uint64_t part = 0, size; part < cache[i].size; part += size) {
            size = BLOCK - (cache[i].at + part) % BLOCK;
            if (size > cache[i].size - part) size = cache[i].size - part;
            if (all || rand() % 100 < keep)
                memcpy(durable + cache[i].at + part, cache[i].bytes + part, size);
        }
        free(cache[i].bytes);
    }
    cached = 0;
}

static void finish(const char *why, int all) {
    size_t lost = cached;
    settle(all);
    fflush(stdout);
    fprintf(stderr, "%s writes=%lu flushes=%lu unflushed=%zu\n", why, writes, flushes, all ? 0 : lost);
    exit(0);
}

static void too_long(int signal) {
    (void)signal;
    fprintf(stderr, "the guest took too long\n");
    _exit(3);
}

static void step(void) {
    if (counting && cut_at && writes + flushes >= cut_at) finish("cut", 0);
}

static uint8_t transfer(uint32_t type, uint64_t at, uint8_t *bytes, uint32_t size) {
    if (at > disk_size || size > disk_size - at || size % SECTOR) return VIRTIO_BLK_S_IOERR;
    if (type == VIRTIO_BLK_T_IN) {
        memcpy(bytes, live + at, size);
        return VIRTIO_BLK_S_OK;
    }
    if (type != VIRTIO_BLK_T_OUT) return VIRTIO_BLK_S_UNSUPP;
    if (cached == room && !(cache = realloc(cache, (room = room * 2 + 64) * sizeof *cache))) err(2, "memory");
    uint8_t *copy = malloc(size);
    if (!copy) err(2, "memory");
    memcpy(copy, bytes, size);
    memcpy(live + at, bytes, size);
    cache[cached++] = (struct waiting){ at, size, copy };
    return VIRTIO_BLK_S_OK;
}

static void serve(void) {
    struct vring_desc *desc = guest(disk.desc, sizeof *desc * disk.size);
    struct vring_avail *avail = guest(disk.avail, 4 + 2 * disk.size);
    struct vring_used *used = guest(disk.used, 4 + sizeof(struct vring_used_elem) * disk.size);
    while (disk.seen != __atomic_load_n(&avail->idx, __ATOMIC_ACQUIRE)) {
        uint16_t head = avail->ring[disk.seen++ % disk.size], at = head;
        struct virtio_blk_outhdr *ask = guest(desc[at].addr, sizeof *ask);
        uint64_t sector = ask->sector * SECTOR;
        uint32_t moved = 1;
        uint8_t result = VIRTIO_BLK_S_OK;
        if (ask->type == VIRTIO_BLK_T_FLUSH) {
            flushes += counting;
            step();
            if (!lying) settle(1);
        } else if (ask->type == VIRTIO_BLK_T_OUT) {
            writes += counting;
        }
        for (at = desc[at].next; desc[at].flags & VRING_DESC_F_NEXT; at = desc[at].next) {
            if (ask->type == VIRTIO_BLK_T_FLUSH) continue;
            uint8_t part = transfer(ask->type, sector, guest(desc[at].addr, desc[at].len), desc[at].len);
            if (part) result = part;
            sector += desc[at].len;
            if (ask->type == VIRTIO_BLK_T_IN) moved += desc[at].len;
        }
        if (ask->type == VIRTIO_BLK_T_OUT) step();
        *(uint8_t *)guest(desc[at].addr, 1) = result;
        used->ring[used->idx % disk.size] = (struct vring_used_elem){ head, moved };
        __atomic_store_n(&used->idx, used->idx + 1, __ATOMIC_RELEASE);
    }
    disk.interrupt |= 1;
}

static uint32_t disk_read(uint64_t at) {
    static struct virtio_blk_config about;
    about.capacity = disk_size / SECTOR;
    about.seg_max = QUEUE - 2;
    if (at >= 0x100 && at + 4 <= 0x100 + sizeof about) return *(uint32_t *)((uint8_t *)&about + at - 0x100);
    switch (at) {
    case 0x00: return 0x74726976;
    case 0x04: return 2;
    case 0x08: return 2;
    case 0x0c: return 1;
    case 0x10: return disk.feature_page ? 1 : 1 << VIRTIO_BLK_F_FLUSH | 1 << VIRTIO_BLK_F_SEG_MAX;
    case 0x34: return QUEUE;
    case 0x44: return disk.ready;
    case 0x60: return disk.interrupt;
    case 0x70: return disk.status;
    default: return 0;
    }
}

static void half(uint64_t *whole, int high, uint32_t value) {
    *whole = high ? (*whole & 0xffffffffUL) | (uint64_t)value << 32 : (*whole & ~0xffffffffUL) | value;
}

static void disk_write(uint64_t at, uint32_t value) {
    switch (at) {
    case 0x14: disk.feature_page = value; break;
    case 0x38: disk.size = value; break;
    case 0x44: disk.ready = value; break;
    case 0x50: serve(); break;
    case 0x64: disk.interrupt &= ~value; break;
    case 0x70: if (!(disk.status = value)) memset(&disk, 0, sizeof disk); break;
    case 0x80: case 0x84: half(&disk.desc, at & 4, value); break;
    case 0x90: case 0x94: half(&disk.avail, at & 4, value); break;
    case 0xa0: case 0xa4: half(&disk.used, at & 4, value); break;
    }
    ioctl(vm, KVM_IRQ_LINE, &(struct kvm_irq_level){ .irq = DISK_IRQ, .level = disk.interrupt != 0 });
}

static void port(struct kvm_run *run) {
    uint8_t *bytes = (uint8_t *)run + run->io.data_offset;
    size_t size = (size_t)run->io.size * run->io.count;
    if (run->io.direction == KVM_EXIT_IO_IN) {
        memset(bytes, run->io.port == 0x3fd ? 0x60 : run->io.port >= 0x3f8 && run->io.port < 0x400 ? 0 : 0xff, size);
    } else if (run->io.port == 0x3f8) {
        fwrite(bytes, 1, size, stderr);
    } else if (run->io.port == 0x500) {
        uint32_t said = *(uint32_t *)bytes;
        fwrite(mail, 1, said < MAIL ? said : MAIL, stdout);
        fflush(stdout);
    } else if (run->io.port == 0x501) {
        if (*bytes == 1) counting = 1;
        else finish("off", 1);
    }
}

static void boot(int cpu, const char *kernel, const char *files, const char *line) {
    size_t size, files_size;
    uint8_t *k = load(kernel, &size, MAP_PRIVATE), *f = load(files, &files_size, MAP_PRIVATE);
    struct boot_params *zero = guest(0x7000, sizeof *zero);
    memcpy(&zero->hdr, k + 0x1f1, sizeof zero->hdr);
    size_t setup = (zero->hdr.setup_sects ? zero->hdr.setup_sects : 4) * 512 + 512;
    memcpy(guest(KERNEL_AT, size - setup), k + setup, size - setup);
    uint64_t files_at = (MEMORY - files_size) & ~0xfffUL;
    memcpy(guest(files_at, files_size), f, files_size);
    strcpy(guest(0x20000, 2048), line);
    zero->hdr.type_of_loader = 0xff;
    zero->hdr.cmd_line_ptr = 0x20000;
    zero->hdr.ramdisk_image = files_at;
    zero->hdr.ramdisk_size = files_size;
    zero->e820_entries = 2;
    zero->e820_table[0] = (struct boot_e820_entry){ 0, 0x9f000, 1 };
    zero->e820_table[1] = (struct boot_e820_entry){ 0x100000, MEMORY - 0x100000, 1 };

    uint64_t *tables = guest(0x9000, 0x6000);
    tables[0] = 0xa003;
    for (uint64_t i = 0; i < 4; i++) tables[512 + i] = (0xb000 + i * 0x1000) | 3;
    for (uint64_t i = 0; i < 2048; i++) tables[1024 + i] = i << 21 | 0x83;
    uint64_t *segments = guest(0x6000, 32);
    segments[2] = 0x00af9a000000ffff;
    segments[3] = 0x00cf92000000ffff;

    struct kvm_sregs s;
    if (ioctl(cpu, KVM_GET_SREGS, &s)) err(2, "registers");
    struct kvm_segment code = { .limit = ~0u, .selector = 0x10, .type = 11, .present = 1, .s = 1, .l = 1, .g = 1 };
    struct kvm_segment data = { .limit = ~0u, .selector = 0x18, .type = 3, .present = 1, .db = 1, .s = 1, .g = 1 };
    s.cs = code;
    s.ds = s.es = s.fs = s.gs = s.ss = data;
    s.gdt.base = 0x6000;
    s.gdt.limit = 31;
    s.cr3 = 0x9000;
    s.cr4 |= 0x20;
    s.cr0 = 0x80050033;
    s.efer |= 0x500;
    struct kvm_regs r = { .rip = KERNEL_AT + 0x200, .rsi = 0x7000, .rsp = 0x8ff0, .rflags = 2 };
    if (ioctl(cpu, KVM_SET_SREGS, &s) || ioctl(cpu, KVM_SET_REGS, &r)) err(2, "registers");
}

int main(int count, char **given) {
    if (count != 9) errx(2, "usage: vm kernel initramfs image cut seed keep%% lying words");
    cut_at = strtoul(given[4], NULL, 10);
    srand(atoi(given[5]));
    keep = atoi(given[6]);
    lying = atoi(given[7]);
    size_t size;
    live = load(given[3], &size, MAP_PRIVATE);
    durable = load(given[3], &size, MAP_SHARED);
    disk_size = size;
    signal(SIGALRM, too_long);
    alarm(120);

    int kvm = open("/dev/kvm", O_RDWR | O_CLOEXEC);
    if (kvm < 0) err(2, "/dev/kvm");
    if ((vm = ioctl(kvm, KVM_CREATE_VM, 0)) < 0) err(2, "vm");
    ioctl(vm, KVM_SET_TSS_ADDR, 0xfffbd000);
    if (ioctl(vm, KVM_CREATE_IRQCHIP) || ioctl(vm, KVM_CREATE_PIT2, &(struct kvm_pit_config){ 0 })) err(2, "timers");
    memory = mmap(NULL, MEMORY, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (memory == MAP_FAILED) err(2, "memory");
    struct kvm_userspace_memory_region region = { .memory_size = MEMORY, .userspace_addr = (uint64_t)memory };
    if (ioctl(vm, KVM_SET_USER_MEMORY_REGION, &region)) err(2, "memory");
    mail = mmap(NULL, MAIL, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mail == MAP_FAILED) err(2, "memory");
    region = (struct kvm_userspace_memory_region){ 1, 0, MAIL_AT, MAIL, (uint64_t)mail };
    if (ioctl(vm, KVM_SET_USER_MEMORY_REGION, &region)) err(2, "memory");
    int cpu = ioctl(vm, KVM_CREATE_VCPU, 0);
    int span = ioctl(kvm, KVM_GET_VCPU_MMAP_SIZE, 0);
    struct kvm_run *run = mmap(NULL, span, PROT_READ | PROT_WRITE, MAP_SHARED, cpu, 0);
    if (cpu < 0 || run == MAP_FAILED) err(2, "processor");
    struct kvm_cpuid2 *features = calloc(1, sizeof *features + 256 * sizeof features->entries[0]);
    features->nent = 256;
    if (ioctl(kvm, KVM_GET_SUPPORTED_CPUID, features) || ioctl(cpu, KVM_SET_CPUID2, features)) err(2, "features");

    char line[1024];
    snprintf(line, sizeof line, "console=ttyS0 loglevel=4 acpi=off noapic nosmp pci=off panic=-1 random.trust_cpu=on "
             "8250.nr_uarts=1 i8042.noaux i8042.nokbd mitigations=off -- %s", given[8]);
    boot(cpu, given[1], given[2], line);
    for (;;) {
        if (ioctl(cpu, KVM_RUN, 0) < 0) err(2, "run");
        switch (run->exit_reason) {
        case KVM_EXIT_IO: port(run); break;
        case KVM_EXIT_MMIO:
            if (run->mmio.phys_addr < DISK_AT || run->mmio.phys_addr >= DISK_AT + 0x200) {
                if (!run->mmio.is_write) memset(run->mmio.data, 0xff, 8);
            } else if (run->mmio.is_write) {
                disk_write(run->mmio.phys_addr - DISK_AT, *(uint32_t *)run->mmio.data);
            } else {
                uint64_t value = disk_read((run->mmio.phys_addr - DISK_AT) & ~3UL) >> 8 * (run->mmio.phys_addr & 3);
                memcpy(run->mmio.data, &value, 8);
            }
            break;
        case KVM_EXIT_HLT: break;
        default: errx(2, "the guest stopped: %u", run->exit_reason);
        }
    }
}
