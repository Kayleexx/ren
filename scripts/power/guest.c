#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <net/if.h>
#include <pty.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/io.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define MAIL (1UL << 20)

static char *mail;

static void push(const char *bytes, size_t size) {
    while (size) {
        size_t part = size < MAIL ? size : MAIL;
        memcpy(mail, bytes, part);
        outl(part, 0x500);
        bytes += part;
        size -= part;
    }
}

static void say(const char *format, ...) {
    char line[512];
    va_list values;
    va_start(values, format);
    int size = vsnprintf(line, sizeof line, format, values);
    va_end(values);
    push(line, size < (int)sizeof line ? size : (int)sizeof line - 1);
}

static void off(void) {
    sync();
    outb(2, 0x501);
    for (;;) pause();
}

static void need(int failed, const char *what) {
    if (!failed) return;
    say("broken %s: %s\n", what, strerror(errno));
    off();
}

static int ren(const char *const *words) {
    int out[2];
    need(pipe2(out, O_CLOEXEC), "pipe");
    pid_t child = fork();
    if (!child) {
        const char *all[16] = { "/bin/ren", "--plain" };
        for (int i = 0; words[i]; i++) all[i + 2] = words[i];
        dup2(out[1], 1);
        dup2(out[1], 2);
        if (chdir("/disk/work")) _exit(9);
        execv(all[0], (char *const *)all);
        _exit(9);
    }
    close(out[1]);
    char text[4096];
    ssize_t n;
    size_t held = 0;
    while (held < sizeof text - 1 && (n = read(out[0], text + held, sizeof text - 1 - held)) > 0) held += n;
    close(out[0]);
    int status = 0;
    waitpid(child, &status, 0);
    text[held] = 0;
    if (status) say("ren %s: exit %d: %s\n", words[0], WEXITSTATUS(status), text);
    return status;
}

#define REN(...) ren((const char *const[]){ __VA_ARGS__, NULL })

static int ask(const char *what, const char *version, const char *run) {
    struct sockaddr_un place = { .sun_family = AF_UNIX, .sun_path = "/disk/data/rend.sock" };
    char text[4096];
    int line = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    need(connect(line, (struct sockaddr *)&place, sizeof place), "connect");
    dprintf(line, "{\"version\":%s,\"request_id\":\"%s\",\"request\":{\"type\":\"%s\",\"run\":\"%s\"}}\n", version, run, what, run);
    ssize_t n;
    size_t held = 0;
    while (held < sizeof text - 1 && (n = read(line, text + held, sizeof text - 1 - held)) > 0) held += n;
    close(line);
    text[held] = 0;
    if (strstr(text, "\"undone\"") && strstr(text, "\"left\":[]")) return 0;
    if (strstr(text, "\"forgotten\"") && strstr(text, "\"left\":null")) return 0;
    say("%s %s: %s\n", what, run, text);
    return 1;
}

static void restore(void) {
    int terminal;
    char text[4096];
    size_t held = 0;
    ssize_t n;
    pid_t child = forkpty(&terminal, NULL, NULL, NULL);
    need(child < 0, "terminal");
    if (!child) {
        if (chdir("/disk/work")) _exit(9);
        execl("/bin/ren", "/bin/ren", "--plain", "work", NULL);
        _exit(9);
    }
    while (held < sizeof text - 1 && (n = read(terminal, text + held, sizeof text - 1 - held)) > 0) {
        held += n;
        text[held] = 0;
        char *asked = strstr(text, "[y/N]");
        if (asked) {
            *asked = ' ';
            need(write(terminal, "y\n", 2) != 2, "answer");
        }
    }
    int status = 0;
    waitpid(child, &status, 0);
    text[held] = 0;
    say(status ? "broken restore: %s\n" : "restored\n", text);
}

static void show(const char *folder) {
    DIR *open_folder = opendir(folder);
    if (!open_folder) return;
    for (struct dirent *entry; (entry = readdir(open_folder));) {
        char path[1024];
        struct stat about;
        snprintf(path, sizeof path, "%s/%s", folder, entry->d_name);
        if (!strcmp(entry->d_name, ".") || !strcmp(entry->d_name, "..") || lstat(path, &about)) continue;
        if (S_ISDIR(about.st_mode)) show(path);
        if (!S_ISREG(about.st_mode)) continue;
        int fd = open(path, O_RDONLY);
        char *bytes = malloc(about.st_size + 1);
        ssize_t held = 0, n;
        while ((n = read(fd, bytes + held, about.st_size - held)) > 0) held += n;
        say("file %s %zd\n", path, held);
        push(bytes, held);
        say("\n");
        free(bytes);
        close(fd);
    }
    closedir(open_folder);
}

int main(int count, char **words) {
    ioperm(0x500, 4, 1);
    mkdir("/proc", 0755), mkdir("/sys", 0755), mkdir("/dev", 0755), mkdir("/tmp", 0777), mkdir("/disk", 0755);
    mount("proc", "/proc", "proc", 0, NULL);
    mount("sys", "/sys", "sysfs", 0, NULL);
    mount("dev", "/dev", "devtmpfs", 0, NULL);
    mkdir("/dev/pts", 0755);
    mount("pts", "/dev/pts", "devpts", 0, "ptmxmode=666");
    mail = mmap(NULL, MAIL, PROT_READ | PROT_WRITE, MAP_SHARED, open("/dev/mem", O_RDWR | O_SYNC | O_CLOEXEC), 0xc0000000);
    if (mail == MAP_FAILED) outb(2, 0x501);
    int module = open("/virtio_mmio.ko", O_RDONLY | O_CLOEXEC);
    need(syscall(SYS_finit_module, module, "device=512@0xd0000000:5", 0), "disk driver");
    struct ifreq link = { .ifr_name = "lo", .ifr_flags = IFF_UP };
    ioctl(socket(AF_INET, SOCK_DGRAM, 0), SIOCSIFFLAGS, &link);
    need(count < 4, "words");
    for (int i = 0; access("/dev/vda", F_OK) && i < 500; i++) usleep(10000);
    need(mount("/dev/vda", "/disk", words[1], 0, NULL), "mount");
    setenv("HOME", "/tmp", 1);
    setenv("PATH", "/bin", 1);
    setenv("REN_DATA_DIR", "/disk/data", 1);
    int first = atoi(words[3]);
    const char *mine[] = { "/disk/work", "/disk/work/a.txt", "/disk/data", "/disk/data/ren.db", "/disk/data/backup-1.db" };
    for (int i = 0; strcmp(words[2], "look") && i < 5; i++)
        if (lchown(mine[i], 0, 0) && errno != ENOENT) need(1, "owner");

    if (!strcmp(words[2], "prepare")) {
        outb(1, 0x501);
        need(REN("settings", "--script", "/disk/model.json", "--no-verify"), "settings");
        need(REN("permissions", "main", "edit_files", "allow"), "permission");
        need(REN("run", "main", "job 000."), "first job");
    } else if (!strcmp(words[2], "upgrade")) {
        outb(1, 0x501);
        REN("work");
    } else if (!strcmp(words[2], "work")) {
        need(REN("work"), "start");
        outb(1, 0x501);
        for (int job = first; job < first + 40; job++) {
            char task[32];
            snprintf(task, sizeof task, "job %03d.", job);
            say("asked %d\n", job);
            if (!REN("run", "main", task)) say("done %d\n", job);
        }
    } else if (!strcmp(words[2], "restore")) {
        outb(1, 0x501);
        restore();
    } else if (!strcmp(words[2], "undo") || !strcmp(words[2], "delete_task")) {
        need(REN("work"), "start");
        outb(1, 0x501);
        char *version = strtok(words[3], ",");
        for (char *run; (run = strtok(NULL, ","));) {
            say("asked %s\n", run);
            if (!ask(words[2], version, run)) say("undone %s\n", run);
        }
    } else if (!strcmp(words[2], "check")) {
        show("/disk/work");
        need(REN("doctor"), "doctor");
        need(REN("work"), "start");
        REN("continue", "main");
        char task[32];
        snprintf(task, sizeof task, "job %03d.", 999);
        need(REN("run", "main", task), "a new job after the cut");
    }
    if (strcmp(words[2], "look")) need(REN("shutdown"), "shutdown");
    say("now\n");
    if (!strcmp(words[2], "check") || !strcmp(words[2], "look")) show("/disk");
    say("end\n");
    umount("/disk");
    off();
}
