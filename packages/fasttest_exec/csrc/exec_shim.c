#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

static char *dup_bytes(const uint8_t *ptr, size_t len) {
    char *buf = (char *)malloc(len + 1);
    if (!buf) return NULL;
    if (len > 0 && ptr) {
        memcpy(buf, ptr, len);
    }
    buf[len] = '\0';
    return buf;
}

static int write_all_fd(int fd, const void *data, size_t len) {
    const uint8_t *p = (const uint8_t *)data;
    size_t off = 0;
    while (off < len) {
        ssize_t n = write(fd, p + off, len - off);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -errno;
        }
        off += (size_t)n;
    }
    return 0;
}

static int mkdir_p_cstr(const char *path) {
    if (!path || path[0] == '\0') return -EINVAL;
    size_t len = strlen(path);
    char *tmp = (char *)malloc(len + 1);
    if (!tmp) return -ENOMEM;
    memcpy(tmp, path, len + 1);
    while (len > 1 && tmp[len - 1] == '/') {
        tmp[--len] = '\0';
    }
    for (char *p = tmp + 1; *p; p++) {
        if (*p == '/') {
            *p = '\0';
            if (mkdir(tmp, 0700) < 0 && errno != EEXIST) {
                int err = errno;
                free(tmp);
                return -err;
            }
            *p = '/';
        }
    }
    if (mkdir(tmp, 0700) < 0 && errno != EEXIST) {
        int err = errno;
        free(tmp);
        return -err;
    }
    free(tmp);
    return 0;
}

static int remove_all_cstr(const char *path) {
    struct stat st;
    if (lstat(path, &st) < 0) {
        if (errno == ENOENT) return 0;
        return -errno;
    }
    if (S_ISDIR(st.st_mode)) {
        DIR *d = opendir(path);
        if (!d) return -errno;
        struct dirent *ent;
        int rc = 0;
        while ((ent = readdir(d)) != NULL) {
            if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) {
                continue;
            }
            size_t plen = strlen(path) + 1 + strlen(ent->d_name) + 1;
            char *child = (char *)malloc(plen);
            if (!child) {
                rc = -ENOMEM;
                break;
            }
            snprintf(child, plen, "%s/%s", path, ent->d_name);
            int sub = remove_all_cstr(child);
            free(child);
            if (sub < 0 && rc == 0) rc = sub;
        }
        closedir(d);
        if (rmdir(path) < 0 && errno != ENOENT && rc == 0) {
            rc = -errno;
        }
        return rc;
    }
    if (unlink(path) < 0 && errno != ENOENT) {
        return -errno;
    }
    return 0;
}

static int64_t wait_status_encode(int status) {
    if (WIFEXITED(status)) {
        return 1000000LL + (int64_t)WEXITSTATUS(status);
    }
    if (WIFSIGNALED(status)) {
        return 2000000LL + (int64_t)WTERMSIG(status);
    }
    return 0;
}

static int split_nul_buf(const uint8_t *buf, size_t len, char ***out_arr, size_t *out_count) {
    if (!buf || len == 0) {
        *out_arr = NULL;
        *out_count = 0;
        return 0;
    }
    size_t count = 0;
    size_t i = 0;
    while (i < len) {
        size_t start = i;
        while (i < len && buf[i] != 0) i++;
        if (i > start || buf[i] == 0) {
            count++;
        }
        i++;
    }
    char **arr = (char **)calloc(count + 1, sizeof(char *));
    if (!arr) return -ENOMEM;
    size_t idx = 0;
    i = 0;
    while (i < len && idx < count) {
        size_t start = i;
        while (i < len && buf[i] != 0) i++;
        size_t slen = i - start;
        arr[idx] = dup_bytes(buf + start, slen);
        if (!arr[idx]) {
            for (size_t j = 0; j < idx; j++) free(arr[j]);
            free(arr);
            return -ENOMEM;
        }
        idx++;
        i++;
    }
    arr[idx] = NULL;
    *out_arr = arr;
    *out_count = idx;
    return 0;
}

static void free_str_arr(char **arr, size_t count) {
    if (!arr) return;
    for (size_t i = 0; i < count; i++) free(arr[i]);
    free(arr);
}

static int env_key_matches(const char *entry, const char *key, size_t key_len) {
    return strncmp(entry, key, key_len) == 0 && entry[key_len] == '=';
}

static int build_envp(
    int clear,
    const uint8_t *set_buf, size_t set_len,
    const uint8_t *rem_buf, size_t rem_len,
    char ***out_envp, size_t *out_count
) {
    char **sets = NULL;
    size_t n_sets = 0;
    char **rems = NULL;
    size_t n_rems = 0;
    int rc = split_nul_buf(set_buf, set_len, &sets, &n_sets);
    if (rc < 0) return rc;
    rc = split_nul_buf(rem_buf, rem_len, &rems, &n_rems);
    if (rc < 0) {
        free_str_arr(sets, n_sets);
        return rc;
    }

    size_t base_count = 0;
    if (!clear && environ) {
        while (environ[base_count]) base_count++;
    }
    size_t cap = base_count + n_sets + 1;
    char **envp = (char **)calloc(cap, sizeof(char *));
    if (!envp) {
        free_str_arr(sets, n_sets);
        free_str_arr(rems, n_rems);
        return -ENOMEM;
    }
    size_t count = 0;

    if (!clear && environ) {
        for (size_t i = 0; i < base_count; i++) {
            const char *e = environ[i];
            int removed = 0;
            for (size_t r = 0; r < n_rems; r++) {
                size_t klen = strlen(rems[r]);
                if (klen > 0 && env_key_matches(e, rems[r], klen)) {
                    removed = 1;
                    break;
                }
            }
            if (removed) continue;
            envp[count] = strdup(e);
            if (!envp[count]) {
                free_str_arr(envp, count);
                free_str_arr(sets, n_sets);
                free_str_arr(rems, n_rems);
                return -ENOMEM;
            }
            count++;
        }
    }

    for (size_t s = 0; s < n_sets; s++) {
        const char *kv = sets[s];
        const char *eq = strchr(kv, '=');
        if (!eq) continue;
        size_t klen = (size_t)(eq - kv);
        int replaced = 0;
        for (size_t i = 0; i < count; i++) {
            if (env_key_matches(envp[i], kv, klen)) {
                char *copy = strdup(kv);
                if (!copy) {
                    free_str_arr(envp, count);
                    free_str_arr(sets, n_sets);
                    free_str_arr(rems, n_rems);
                    return -ENOMEM;
                }
                free(envp[i]);
                envp[i] = copy;
                replaced = 1;
                break;
            }
        }
        if (!replaced) {
            envp[count] = strdup(kv);
            if (!envp[count]) {
                free_str_arr(envp, count);
                free_str_arr(sets, n_sets);
                free_str_arr(rems, n_rems);
                return -ENOMEM;
            }
            count++;
        }
    }

    envp[count] = NULL;
    free_str_arr(sets, n_sets);
    free_str_arr(rems, n_rems);
    *out_envp = envp;
    *out_count = count;
    return 0;
}

/* ---- Basic process / syscall helpers ---- */

int64_t ft_exec_getpid(void) {
    return (int64_t)getpid();
}

int64_t ft_exec_getppid(void) {
    return (int64_t)getppid();
}

int64_t ft_exec_getuid(void) {
    return (int64_t)getuid();
}

int64_t ft_exec_pidfd_open(int64_t pid) {
    long fd = syscall(SYS_pidfd_open, (pid_t)pid, 0u);
    if (fd < 0) return -(int64_t)errno;
    return (int64_t)fd;
}

int64_t ft_exec_pidfd_send_signal(int64_t pidfd, int64_t sig) {
    long rc = syscall(SYS_pidfd_send_signal, (int)pidfd, (int)sig, NULL, 0u);
    if (rc < 0) return -(int64_t)errno;
    return 0;
}

int64_t ft_exec_killpg(int64_t pgid, int64_t sig) {
    if (killpg((pid_t)pgid, (int)sig) < 0) return -(int64_t)errno;
    return 0;
}

int64_t ft_exec_kill_self(int64_t sig) {
    if (kill(getpid(), (int)sig) < 0) return -(int64_t)errno;
    return 0;
}

int64_t ft_exec_kill_pid(int64_t pid, int64_t sig) {
    if (kill((pid_t)pid, (int)sig) < 0) return -(int64_t)errno;
    return 0;
}

int64_t ft_exec_set_child_subreaper(int64_t enable) {
    if (prctl(PR_SET_CHILD_SUBREAPER, enable ? 1 : 0, 0, 0, 0) < 0) {
        return -(int64_t)errno;
    }
    return 0;
}

int64_t ft_exec_get_child_subreaper(void) {
    int val = 0;
    if (prctl(PR_GET_CHILD_SUBREAPER, &val, 0, 0, 0) < 0) {
        return -(int64_t)errno;
    }
    return val ? 1 : 0;
}

int64_t ft_exec_set_pdeathsig(int64_t sig) {
    if (prctl(PR_SET_PDEATHSIG, (unsigned long)sig, 0, 0, 0) < 0) {
        return -(int64_t)errno;
    }
    return 0;
}

int64_t ft_exec_statvfs_avail(const uint8_t *path, size_t len) {
    char *buf = dup_bytes(path, len);
    if (!buf) return -ENOMEM;
    struct statvfs st;
    int rc = statvfs(buf, &st);
    int err = errno;
    free(buf);
    if (rc < 0) return -(int64_t)err;
    uint64_t frsize = st.f_frsize == 0 ? (uint64_t)st.f_bsize : (uint64_t)st.f_frsize;
    uint64_t avail = (uint64_t)st.f_bavail * frsize;
    if (avail > (uint64_t)INT64_MAX) return INT64_MAX;
    return (int64_t)avail;
}

int64_t ft_exec_close_fd(int64_t fd) {
    if (fd < 0) return 0;
    if (close((int)fd) < 0) return -(int64_t)errno;
    return 0;
}

/* ---- Time helpers ---- */

int64_t ft_exec_now_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) < 0) return 0;
    return (int64_t)ts.tv_sec * 1000LL + (int64_t)(ts.tv_nsec / 1000000L);
}

int64_t ft_exec_now_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_REALTIME, &ts) < 0) return 0;
    return (int64_t)ts.tv_sec * 1000000000LL + (int64_t)ts.tv_nsec;
}

int64_t ft_exec_sleep_ms(int64_t ms) {
    if (ms <= 0) return 0;
    struct timespec req;
    req.tv_sec = ms / 1000LL;
    req.tv_nsec = (ms % 1000LL) * 1000000L;
    while (nanosleep(&req, &req) < 0 && errno == EINTR) {
        /* keep sleeping remaining time */
    }
    return 0;
}

/* ---- Filesystem helpers ---- */

int64_t ft_exec_file_len(const uint8_t *path, size_t len) {
    char *p = dup_bytes(path, len);
    if (!p) return -ENOMEM;
    struct stat st;
    int rc = stat(p, &st);
    int err = errno;
    free(p);
    if (rc < 0) return -(int64_t)err;
    return (int64_t)st.st_size;
}

int64_t ft_exec_file_mode(const uint8_t *path, size_t len) {
    char *p = dup_bytes(path, len);
    if (!p) return -ENOMEM;
    struct stat st;
    int rc = stat(p, &st);
    int err = errno;
    free(p);
    if (rc < 0) return -(int64_t)err;
    return (int64_t)(st.st_mode & 0777);
}

int64_t ft_exec_file_mtime_ns(const uint8_t *path, size_t len) {
    char *p = dup_bytes(path, len);
    if (!p) return -ENOMEM;
    struct stat st;
    int rc = stat(p, &st);
    int err = errno;
    free(p);
    if (rc < 0) return -(int64_t)err;
    return (int64_t)st.st_mtim.tv_sec * 1000000000LL + (int64_t)st.st_mtim.tv_nsec;
}

int64_t ft_exec_file_exists(const uint8_t *path, size_t len) {
    char *p = dup_bytes(path, len);
    if (!p) return 0;
    struct stat st;
    int rc = stat(p, &st);
    free(p);
    return rc == 0 ? 1 : 0;
}

int64_t ft_exec_is_dir(const uint8_t *path, size_t len) {
    char *p = dup_bytes(path, len);
    if (!p) return 0;
    struct stat st;
    int rc = stat(p, &st);
    free(p);
    return (rc == 0 && S_ISDIR(st.st_mode)) ? 1 : 0;
}

int64_t ft_exec_is_file(const uint8_t *path, size_t len) {
    char *p = dup_bytes(path, len);
    if (!p) return 0;
    struct stat st;
    int rc = stat(p, &st);
    free(p);
    return (rc == 0 && S_ISREG(st.st_mode)) ? 1 : 0;
}

int64_t ft_exec_mkdir_all(const uint8_t *path, size_t len) {
    char *p = dup_bytes(path, len);
    if (!p) return -ENOMEM;
    int rc = mkdir_p_cstr(p);
    free(p);
    return (int64_t)rc;
}

int64_t ft_exec_remove_all(const uint8_t *path, size_t len) {
    char *p = dup_bytes(path, len);
    if (!p) return -ENOMEM;
    int rc = remove_all_cstr(p);
    free(p);
    return (int64_t)rc;
}

int64_t ft_exec_write_file(const uint8_t *path, size_t plen, const uint8_t *data, size_t dlen) {
    char *p = dup_bytes(path, plen);
    if (!p) return -ENOMEM;
    int fd = open(p, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
    int err = errno;
    free(p);
    if (fd < 0) return -(int64_t)err;
    int rc = write_all_fd(fd, data, dlen);
    close(fd);
    return (int64_t)rc;
}

int64_t ft_exec_read_file_at(const uint8_t *path, size_t plen, int64_t offset, uint8_t *out, size_t out_len) {
    char *p = dup_bytes(path, plen);
    if (!p) return -ENOMEM;
    int fd = open(p, O_RDONLY | O_CLOEXEC);
    int err = errno;
    free(p);
    if (fd < 0) return -(int64_t)err;
    if (offset > 0 && lseek(fd, (off_t)offset, SEEK_SET) < 0) {
        err = errno;
        close(fd);
        return -(int64_t)err;
    }
    size_t total = 0;
    while (total < out_len) {
        ssize_t n = read(fd, out + total, out_len - total);
        if (n < 0) {
            if (errno == EINTR) continue;
            err = errno;
            close(fd);
            return -(int64_t)err;
        }
        if (n == 0) break;
        total += (size_t)n;
    }
    close(fd);
    return (int64_t)total;
}

int64_t ft_exec_copy_file(const uint8_t *src, size_t slen, const uint8_t *dst, size_t dlen) {
    char *sp = dup_bytes(src, slen);
    char *dp = dup_bytes(dst, dlen);
    if (!sp || !dp) {
        free(sp);
        free(dp);
        return -ENOMEM;
    }
    int in_fd = open(sp, O_RDONLY | O_CLOEXEC);
    if (in_fd < 0) {
        int err = errno;
        free(sp);
        free(dp);
        return -(int64_t)err;
    }
    int out_fd = open(dp, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
    if (out_fd < 0) {
        int err = errno;
        close(in_fd);
        free(sp);
        free(dp);
        return -(int64_t)err;
    }
    free(sp);
    free(dp);
    uint8_t buf[65536];
    int rc = 0;
    for (;;) {
        ssize_t n = read(in_fd, buf, sizeof(buf));
        if (n < 0) {
            if (errno == EINTR) continue;
            rc = -errno;
            break;
        }
        if (n == 0) break;
        rc = write_all_fd(out_fd, buf, (size_t)n);
        if (rc < 0) break;
    }
    close(in_fd);
    close(out_fd);
    return (int64_t)rc;
}

int64_t ft_exec_truncate_head_tail(const uint8_t *path, size_t plen, int64_t initial, int64_t keep_delta) {
    char *p = dup_bytes(path, plen);
    if (!p) return -ENOMEM;
    int fd = open(p, O_RDWR | O_CLOEXEC);
    int err = errno;
    free(p);
    if (fd < 0) return -(int64_t)err;

    struct stat st;
    if (fstat(fd, &st) < 0) {
        err = errno;
        close(fd);
        return -(int64_t)err;
    }
    int64_t now = (int64_t)st.st_size;
    int64_t init = initial < 0 ? 0 : initial;
    int64_t delta = now > init ? now - init : 0;
    if (keep_delta < 0) keep_delta = 0;
    if (delta <= keep_delta) {
        close(fd);
        return 0;
    }
    if (keep_delta == 0) {
        int rc = ftruncate(fd, (off_t)init) < 0 ? -errno : 0;
        close(fd);
        return (int64_t)rc;
    }
    int64_t head_len = keep_delta / 2;
    int64_t tail_len = keep_delta - head_len;
    off_t read_pos = (off_t)(now - tail_len);
    off_t write_pos = (off_t)(init + head_len);
    uint8_t buf[65536];
    int64_t remaining = tail_len;
    while (remaining > 0) {
        size_t to_read = remaining > (int64_t)sizeof(buf) ? sizeof(buf) : (size_t)remaining;
        if (lseek(fd, read_pos, SEEK_SET) < 0) {
            err = errno;
            close(fd);
            return -(int64_t)err;
        }
        size_t got = 0;
        while (got < to_read) {
            ssize_t n = read(fd, buf + got, to_read - got);
            if (n < 0) {
                if (errno == EINTR) continue;
                err = errno;
                close(fd);
                return -(int64_t)err;
            }
            if (n == 0) {
                close(fd);
                return -EIO;
            }
            got += (size_t)n;
        }
        if (lseek(fd, write_pos, SEEK_SET) < 0) {
            err = errno;
            close(fd);
            return -(int64_t)err;
        }
        int wrc = write_all_fd(fd, buf, to_read);
        if (wrc < 0) {
            close(fd);
            return (int64_t)wrc;
        }
        read_pos += (off_t)to_read;
        write_pos += (off_t)to_read;
        remaining -= (int64_t)to_read;
    }
    int rc = ftruncate(fd, (off_t)(init + keep_delta)) < 0 ? -errno : 0;
    close(fd);
    return (int64_t)rc;
}

int64_t ft_exec_getenv_into(const uint8_t *name, size_t nlen, uint8_t *out, size_t out_len) {
    char *k = dup_bytes(name, nlen);
    if (!k) return -ENOMEM;
    const char *v = getenv(k);
    free(k);
    if (!v) return -1;
    size_t vlen = strlen(v);
    if (vlen > out_len) return -2;
    if (vlen > 0) memcpy(out, v, vlen);
    return (int64_t)vlen;
}

int64_t ft_exec_environ_into(uint8_t *out, size_t out_len) {
    if (!environ) return 0;
    size_t pos = 0;
    for (size_t i = 0; environ[i]; i++) {
        size_t len = strlen(environ[i]) + 1;
        if (pos + len > out_len) return -ENOSPC;
        memcpy(out + pos, environ[i], len);
        pos += len;
    }
    return (int64_t)pos;
}

int64_t ft_exec_list_dir_into(const uint8_t *path, size_t plen, uint8_t *out, size_t out_len) {
    char *p = dup_bytes(path, plen);
    if (!p) return -ENOMEM;
    DIR *d = opendir(p);
    int err = errno;
    free(p);
    if (!d) return -(int64_t)err;
    size_t pos = 0;
    struct dirent *ent;
    while ((ent = readdir(d)) != NULL) {
        if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) {
            continue;
        }
        size_t nlen = strlen(ent->d_name);
        if (pos + nlen + 1 > out_len) {
            closedir(d);
            return -ENOSPC;
        }
        memcpy(out + pos, ent->d_name, nlen);
        pos += nlen;
        out[pos++] = 0;
    }
    closedir(d);
    return (int64_t)pos;
}

/* ---- Signal self-pipe (async-signal-safe) ---- */

static volatile sig_atomic_t g_early_sigint = 0;
static volatile sig_atomic_t g_early_sigterm = 0;
static volatile sig_atomic_t g_sig_write_fd = -1;
static int g_sig_read_fd = -1;
static int g_sig_installed = 0;
static struct sigaction g_prev_sigint;
static struct sigaction g_prev_sigterm;

static void ft_early_signal_handler(int sig) {
    if (sig == SIGINT) g_early_sigint = 1;
    if (sig == SIGTERM) g_early_sigterm = 1;
}

static void ft_pipe_signal_handler(int sig) {
    int saved_errno = errno;
    int fd = (int)g_sig_write_fd;
    if (fd >= 0) {
        uint8_t b = (uint8_t)(sig & 0xff);
        ssize_t n = write(fd, &b, 1);
        (void)n;
    }
    errno = saved_errno;
}

int64_t ft_exec_arm_early_cancel(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = ft_early_signal_handler;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;
    if (sigaction(SIGINT, &sa, NULL) < 0) return -(int64_t)errno;
    if (sigaction(SIGTERM, &sa, NULL) < 0) return -(int64_t)errno;
    return 0;
}

int64_t ft_exec_signal_install(void) {
    if (g_sig_installed) {
        return (int64_t)g_sig_read_fd;
    }
    int fds[2];
    if (pipe2(fds, O_NONBLOCK | O_CLOEXEC) < 0) {
        return -(int64_t)errno;
    }
    g_sig_read_fd = fds[0];
    g_sig_write_fd = fds[1];

    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = ft_pipe_signal_handler;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;

    if (sigaction(SIGINT, &sa, &g_prev_sigint) < 0) {
        int err = errno;
        close(fds[0]);
        close(fds[1]);
        g_sig_read_fd = -1;
        g_sig_write_fd = -1;
        return -(int64_t)err;
    }
    if (sigaction(SIGTERM, &sa, &g_prev_sigterm) < 0) {
        int err = errno;
        sigaction(SIGINT, &g_prev_sigint, NULL);
        close(fds[0]);
        close(fds[1]);
        g_sig_read_fd = -1;
        g_sig_write_fd = -1;
        return -(int64_t)err;
    }
    g_sig_installed = 1;

    if (g_early_sigint) {
        g_early_sigint = 0;
        uint8_t b = (uint8_t)SIGINT;
        ssize_t n = write(fds[1], &b, 1);
        (void)n;
    }
    if (g_early_sigterm) {
        g_early_sigterm = 0;
        uint8_t b = (uint8_t)SIGTERM;
        ssize_t n = write(fds[1], &b, 1);
        (void)n;
    }
    return (int64_t)g_sig_read_fd;
}

int64_t ft_exec_signal_drain(int64_t read_fd) {
    if (read_fd < 0) return 0;
    uint8_t buf[64];
    int64_t total = 0;
    for (;;) {
        ssize_t n = read((int)read_fd, buf, sizeof(buf));
        if (n > 0) {
            total += (int64_t)n;
            continue;
        }
        if (n < 0 && errno == EINTR) continue;
        break;
    }
    return total;
}

int64_t ft_exec_signal_uninstall(void) {
    if (!g_sig_installed) return 0;
    int rfd = g_sig_read_fd;
    int wfd = (int)g_sig_write_fd;
    g_sig_write_fd = -1;
    g_sig_read_fd = -1;
    g_sig_installed = 0;
    sigaction(SIGINT, &g_prev_sigint, NULL);
    sigaction(SIGTERM, &g_prev_sigterm, NULL);
    if (rfd >= 0) close(rfd);
    if (wfd >= 0) close(wfd);
    return 0;
}

/* ---- CancelToken (atomic flag + self-pipe) ---- */

typedef struct {
    _Atomic int fired;
    _Atomic int refs;
    int read_fd;
    int write_fd;
} ft_cancel_t;

int64_t ft_exec_cancel_new(void) {
    int fds[2];
    if (pipe2(fds, O_NONBLOCK | O_CLOEXEC) < 0) {
        return -(int64_t)errno;
    }
    ft_cancel_t *c = (ft_cancel_t *)malloc(sizeof(ft_cancel_t));
    if (!c) {
        close(fds[0]);
        close(fds[1]);
        return -ENOMEM;
    }
    atomic_init(&c->fired, 0);
    atomic_init(&c->refs, 1);
    c->read_fd = fds[0];
    c->write_fd = fds[1];
    return (int64_t)(uintptr_t)c;
}

int64_t ft_exec_cancel_clone(int64_t handle) {
    if (handle <= 0) return handle;
    ft_cancel_t *c = (ft_cancel_t *)(uintptr_t)handle;
    atomic_fetch_add_explicit(&c->refs, 1, memory_order_relaxed);
    return handle;
}

int64_t ft_exec_cancel_cancel(int64_t handle) {
    if (handle <= 0) return 0;
    ft_cancel_t *c = (ft_cancel_t *)(uintptr_t)handle;
    int prev = atomic_exchange_explicit(&c->fired, 1, memory_order_seq_cst);
    if (!prev) {
        uint8_t b = 'x';
        ssize_t n = write(c->write_fd, &b, 1);
        (void)n;
    }
    return 0;
}

int64_t ft_exec_cancel_is_cancelled(int64_t handle) {
    if (handle <= 0) return 0;
    ft_cancel_t *c = (ft_cancel_t *)(uintptr_t)handle;
    return atomic_load_explicit(&c->fired, memory_order_seq_cst) ? 1 : 0;
}

int64_t ft_exec_cancel_read_fd(int64_t handle) {
    if (handle <= 0) return -1;
    ft_cancel_t *c = (ft_cancel_t *)(uintptr_t)handle;
    return (int64_t)c->read_fd;
}

int64_t ft_exec_cancel_drain(int64_t handle) {
    if (handle <= 0) return 0;
    ft_cancel_t *c = (ft_cancel_t *)(uintptr_t)handle;
    uint8_t buf[64];
    int64_t total = 0;
    for (;;) {
        ssize_t n = read(c->read_fd, buf, sizeof(buf));
        if (n > 0) {
            total += (int64_t)n;
            continue;
        }
        if (n < 0 && errno == EINTR) continue;
        break;
    }
    return total;
}

int64_t ft_exec_cancel_release(int64_t handle) {
    if (handle <= 0) return 0;
    ft_cancel_t *c = (ft_cancel_t *)(uintptr_t)handle;
    if (atomic_fetch_sub_explicit(&c->refs, 1, memory_order_acq_rel) == 1) {
        close(c->read_fd);
        close(c->write_fd);
        free(c);
    }
    return 0;
}

/* ---- Spawn / wait / poll ---- */

int64_t ft_exec_spawn(
    const uint8_t *argv_buf, size_t argv_len,
    const uint8_t *cwd_buf, size_t cwd_len,
    const uint8_t *stdout_path, size_t stdout_len,
    const uint8_t *stderr_path, size_t stderr_len,
    const uint8_t *env_set_buf, size_t env_set_len,
    const uint8_t *env_rem_buf, size_t env_rem_len,
    int64_t env_clear,
    int64_t merge_streams,
    int64_t use_setsid,
    int64_t pdeathsig
) {
    char **argv = NULL;
    size_t argc = 0;
    int rc = split_nul_buf(argv_buf, argv_len, &argv, &argc);
    if (rc < 0) return (int64_t)rc;
    if (argc == 0 || !argv || !argv[0] || argv[0][0] == '\0') {
        free_str_arr(argv, argc);
        return -EINVAL;
    }

    char **envp = NULL;
    size_t envc = 0;
    rc = build_envp(env_clear != 0, env_set_buf, env_set_len, env_rem_buf, env_rem_len, &envp, &envc);
    if (rc < 0) {
        free_str_arr(argv, argc);
        return (int64_t)rc;
    }

    char *cwd = cwd_len > 0 ? dup_bytes(cwd_buf, cwd_len) : NULL;
    char *out_p = dup_bytes(stdout_path, stdout_len);
    char *err_p = dup_bytes(stderr_path, stderr_len);
    if (!out_p || !err_p || (cwd_len > 0 && !cwd)) {
        free(cwd);
        free(out_p);
        free(err_p);
        free_str_arr(argv, argc);
        free_str_arr(envp, envc);
        return -ENOMEM;
    }

    int out_fd = open(out_p, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
    if (out_fd < 0) {
        int err = errno;
        free(cwd);
        free(out_p);
        free(err_p);
        free_str_arr(argv, argc);
        free_str_arr(envp, envc);
        return -(int64_t)err;
    }
    (void)fchmod(out_fd, 0600);

    int err_fd = open(err_p, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
    if (err_fd < 0) {
        int err = errno;
        close(out_fd);
        free(cwd);
        free(out_p);
        free(err_p);
        free_str_arr(argv, argc);
        free_str_arr(envp, envc);
        return -(int64_t)err;
    }
    (void)fchmod(err_fd, 0600);

    int devnull = open("/dev/null", O_RDONLY | O_CLOEXEC);
    if (devnull < 0) {
        int err = errno;
        close(out_fd);
        close(err_fd);
        free(cwd);
        free(out_p);
        free(err_p);
        free_str_arr(argv, argc);
        free_str_arr(envp, envc);
        return -(int64_t)err;
    }

    int err_pipe[2];
    if (pipe2(err_pipe, O_CLOEXEC) < 0) {
        int err = errno;
        close(devnull);
        close(out_fd);
        close(err_fd);
        free(cwd);
        free(out_p);
        free(err_p);
        free_str_arr(argv, argc);
        free_str_arr(envp, envc);
        return -(int64_t)err;
    }

    pid_t orig_ppid = getpid();
    pid_t pid = fork();
    if (pid < 0) {
        int err = errno;
        close(err_pipe[0]);
        close(err_pipe[1]);
        close(devnull);
        close(out_fd);
        close(err_fd);
        free(cwd);
        free(out_p);
        free(err_p);
        free_str_arr(argv, argc);
        free_str_arr(envp, envc);
        return -(int64_t)err;
    }

    if (pid == 0) {
        /* Child process */
        if (use_setsid) {
            (void)setsid();
        } else {
            (void)setpgid(0, 0);
        }
        if (pdeathsig > 0) {
            (void)prctl(PR_SET_PDEATHSIG, (unsigned long)pdeathsig, 0, 0, 0);
            if (getppid() != orig_ppid) {
                _exit(126);
            }
        }
        /* Restore default SIGINT/SIGTERM dispositions for child */
        signal(SIGINT, SIG_DFL);
        signal(SIGTERM, SIG_DFL);

        (void)dup2(devnull, STDIN_FILENO);
        (void)dup2(out_fd, STDOUT_FILENO);
        (void)dup2(merge_streams ? out_fd : err_fd, STDERR_FILENO);

        if (devnull > STDERR_FILENO) close(devnull);
        if (out_fd > STDERR_FILENO) close(out_fd);
        if (err_fd > STDERR_FILENO && err_fd != out_fd) close(err_fd);
        close(err_pipe[0]);

        if (cwd && chdir(cwd) < 0) {
            int e = errno;
            ssize_t n = write(err_pipe[1], &e, sizeof(e));
            (void)n;
            _exit(127);
        }

        /* execvpe searches PATH using the provided envp (or inherited PATH when unset). */
        execvpe(argv[0], argv, envp);
        int e = errno;
        ssize_t n = write(err_pipe[1], &e, sizeof(e));
        (void)n;
        _exit(127);
    }

    /* Parent */
    close(err_pipe[1]);
    close(devnull);
    close(out_fd);
    close(err_fd);
    free(cwd);
    free(out_p);
    free(err_p);
    free_str_arr(argv, argc);
    free_str_arr(envp, envc);

    if (!use_setsid) {
        /* Best-effort to avoid parent-vs-child setpgid race */
        (void)setpgid(pid, pid);
    }

    int child_err = 0;
    size_t got = 0;
    while (got < sizeof(child_err)) {
        ssize_t n = read(err_pipe[0], ((uint8_t *)&child_err) + got, sizeof(child_err) - got);
        if (n < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (n == 0) break;
        got += (size_t)n;
    }
    close(err_pipe[0]);

    if (got == sizeof(child_err) && child_err != 0) {
        int st = 0;
        while (waitpid(pid, &st, 0) < 0 && errno == EINTR) {}
        return -(int64_t)child_err;
    }
    return (int64_t)pid;
}

int64_t ft_exec_try_wait(int64_t pid) {
    int status = 0;
    pid_t rc;
    do {
        rc = waitpid((pid_t)pid, &status, WNOHANG);
    } while (rc < 0 && errno == EINTR);
    if (rc == 0) return 0;
    if (rc < 0) return -(int64_t)errno;
    return wait_status_encode(status);
}

int64_t ft_exec_wait_blocking(int64_t pid) {
    int status = 0;
    pid_t rc;
    do {
        rc = waitpid((pid_t)pid, &status, 0);
    } while (rc < 0 && errno == EINTR);
    if (rc < 0) return -(int64_t)errno;
    return wait_status_encode(status);
}

int64_t ft_exec_reap_zombies(void) {
    int status = 0;
    int64_t reaped = 0;
    for (;;) {
        pid_t rc = waitpid(-1, &status, WNOHANG);
        if (rc > 0) {
            reaped++;
            continue;
        }
        if (rc < 0 && errno == EINTR) continue;
        break;
    }
    return reaped;
}

int64_t ft_exec_poll3(int64_t pidfd, int64_t sig_fd, int64_t cancel_fd, int64_t timeout_ms) {
    struct pollfd fds[3];
    int roles[3];
    nfds_t nfds = 0;
    if (pidfd >= 0) {
        fds[nfds].fd = (int)pidfd;
        fds[nfds].events = POLLIN;
        fds[nfds].revents = 0;
        roles[nfds] = 1;
        nfds++;
    }
    if (sig_fd >= 0) {
        fds[nfds].fd = (int)sig_fd;
        fds[nfds].events = POLLIN;
        fds[nfds].revents = 0;
        roles[nfds] = 2;
        nfds++;
    }
    if (cancel_fd >= 0) {
        fds[nfds].fd = (int)cancel_fd;
        fds[nfds].events = POLLIN;
        fds[nfds].revents = 0;
        roles[nfds] = 4;
        nfds++;
    }
    if (nfds == 0) {
        if (timeout_ms > 0) (void)ft_exec_sleep_ms(timeout_ms);
        return 0;
    }
    int rc = poll(fds, nfds, (int)timeout_ms);
    if (rc < 0) return -(int64_t)errno;
    if (rc == 0) return 0;
    int64_t mask = 0;
    for (nfds_t i = 0; i < nfds; i++) {
        if (fds[i].revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL)) {
            mask |= roles[i];
        }
    }
    return mask;
}

/* Fast pipe-based stdout capture via posix_spawnp (zero temp files, zero fork page-table copy).
 * Returns ((exit_code & 0xff) << 32) | bytes_read on success, or negative -errno on failure.
 * If stdout fills the entire out_len buffer, drains remaining output and returns bytes_read == out_len. */
int64_t ft_exec_capture_stdout(
    const uint8_t *argv_ptr, size_t argv_len,
    const uint8_t *cwd_ptr, size_t cwd_len,
    uint8_t *out_ptr, size_t out_len
) {
    char **argv = NULL;
    size_t argc = 0;
    int s_rc = split_nul_buf(argv_ptr, argv_len, &argv, &argc);
    if (s_rc < 0 || !argv || argc == 0 || !argv[0] || argv[0][0] == '\0') {
        free_str_arr(argv, argc);
        return -(int64_t)EINVAL;
    }
    char *cwd = (cwd_len > 0 && cwd_ptr) ? dup_bytes(cwd_ptr, cwd_len) : NULL;

    int pfd[2];
    if (pipe2(pfd, O_CLOEXEC) < 0) {
        int e = errno;
        free(cwd);
        free_str_arr(argv, argc);
        return -(int64_t)e;
    }

    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_addopen(&fa, STDIN_FILENO, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_adddup2(&fa, pfd[1], STDOUT_FILENO);
    posix_spawn_file_actions_addopen(&fa, STDERR_FILENO, "/dev/null", O_WRONLY, 0);
    posix_spawn_file_actions_addclose(&fa, pfd[0]);
    posix_spawn_file_actions_addclose(&fa, pfd[1]);
    if (cwd) {
        posix_spawn_file_actions_addchdir_np(&fa, cwd);
    }

    pid_t pid = -1;
    int rc = posix_spawnp(&pid, argv[0], &fa, NULL, argv, environ);
    posix_spawn_file_actions_destroy(&fa);
    close(pfd[1]);
    free(cwd);
    free_str_arr(argv, argc);

    if (rc != 0) {
        close(pfd[0]);
        return -(int64_t)rc;
    }

    size_t total = 0;
    uint8_t drain[4096];
    for (;;) {
        ssize_t n;
        if (total < out_len) {
            n = read(pfd[0], out_ptr + total, out_len - total);
        } else {
            n = read(pfd[0], drain, sizeof(drain));
        }
        if (n < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (n == 0) break;
        if (total < out_len) {
            total += (size_t)n;
        }
    }
    close(pfd[0]);

    int st = 0;
    while (waitpid(pid, &st, 0) < 0 && errno == EINTR) {}
    int code = WIFEXITED(st) ? WEXITSTATUS(st) : 255;
    return (((int64_t)(code & 0xff)) << 32) | (int64_t)(total & 0xffffffffu);
}

int64_t ft_exec_realpath(const uint8_t *path_ptr, size_t path_len, uint8_t *out_ptr, size_t out_len) {
    char *p = (char *)malloc(path_len + 1);
    if (!p) return -ENOMEM;
    if (path_len > 0) memcpy(p, path_ptr, path_len);
    p[path_len] = '\0';
    char *resolved = realpath(p, NULL);
    free(p);
    if (!resolved) return -errno;
    size_t rlen = strlen(resolved);
    if (rlen > out_len) {
        free(resolved);
        return -ENOSPC;
    }
    memcpy(out_ptr, resolved, rlen);
    free(resolved);
    return (int64_t)rlen;
}
