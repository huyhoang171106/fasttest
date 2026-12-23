#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

int64_t ft_exec_getpid(void) {
    return (int64_t)getpid();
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

int64_t ft_exec_set_child_subreaper(int64_t enable) {
    if (prctl(PR_SET_CHILD_SUBREAPER, enable ? 1 : 0, 0, 0, 0) < 0) {
        return -(int64_t)errno;
    }
    return 0;
}

int64_t ft_exec_statvfs_avail(const uint8_t *path, size_t len) {
    char *buf = (char *)malloc(len + 1);
    if (!buf) return -ENOMEM;
    memcpy(buf, path, len);
    buf[len] = '\0';
    struct statvfs st;
    int rc = statvfs(buf, &st);
    int err = errno;
    free(buf);
    if (rc < 0) return -(int64_t)err;
    return (int64_t)((uint64_t)st.f_bavail * (uint64_t)st.f_frsize);
}

int64_t ft_exec_close_fd(int64_t fd) {
    if (fd < 0) return 0;
    if (close((int)fd) < 0) return -(int64_t)errno;
    return 0;
}
