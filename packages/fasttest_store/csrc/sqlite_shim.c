#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <signal.h>
#include <sqlite3.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/random.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static char *ft_dup_cstr(const uint8_t *ptr, size_t len) {
    char *buf = (char *)malloc(len + 1);
    if (!buf) return NULL;
    if (len > 0) memcpy(buf, ptr, len);
    buf[len] = '\0';
    return buf;
}

static uint64_t ft_tmp_seq = 0;

// -- SQLite FFI -------------------------------------------------------------

int64_t ft_sql_libversion_number(void) {
    return (int64_t)sqlite3_libversion_number();
}

int64_t ft_sql_open(const uint8_t *path, size_t len, int64_t flags) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    sqlite3 *db = NULL;
    int rc = sqlite3_open_v2(buf, &db, (int)flags, NULL);
    free(buf);
    if (rc != SQLITE_OK) {
        if (db) sqlite3_close(db);
        return -(int64_t)rc;
    }
    return (int64_t)(uintptr_t)db;
}

int64_t ft_sql_close(int64_t handle) {
    if (handle <= 0) return 0;
    sqlite3 *db = (sqlite3 *)(uintptr_t)handle;
    return (int64_t)sqlite3_close_v2(db);
}

int64_t ft_sql_exec(int64_t handle, const uint8_t *sql, size_t len) {
    if (handle <= 0) return -1;
    sqlite3 *db = (sqlite3 *)(uintptr_t)handle;
    char *buf = ft_dup_cstr(sql, len);
    if (!buf) return -ENOMEM;
    char *err = NULL;
    int rc = sqlite3_exec(db, buf, NULL, NULL, &err);
    if (err) sqlite3_free(err);
    free(buf);
    return (int64_t)rc;
}

int64_t ft_sql_last_errcode(int64_t handle) {
    if (handle <= 0) return -1;
    sqlite3 *db = (sqlite3 *)(uintptr_t)handle;
    return (int64_t)sqlite3_errcode(db);
}

int64_t ft_sql_errmsg(int64_t handle, uint8_t *out, size_t out_len) {
    if (handle <= 0) return 0;
    sqlite3 *db = (sqlite3 *)(uintptr_t)handle;
    const char *msg = sqlite3_errmsg(db);
    if (!msg) return 0;
    size_t n = strlen(msg);
    if (out && out_len > 0) {
        size_t copy = n < out_len ? n : out_len;
        memcpy(out, msg, copy);
    }
    return (int64_t)n;
}

int64_t ft_sql_last_insert_rowid(int64_t handle) {
    if (handle <= 0) return 0;
    sqlite3 *db = (sqlite3 *)(uintptr_t)handle;
    return (int64_t)sqlite3_last_insert_rowid(db);
}

int64_t ft_sql_changes(int64_t handle) {
    if (handle <= 0) return 0;
    sqlite3 *db = (sqlite3 *)(uintptr_t)handle;
    return (int64_t)sqlite3_changes(db);
}

int64_t ft_sql_is_corrupt_code(int64_t code) {
    int64_t c = code < 0 ? -code : code;
    int64_t primary = c & 0xFF;
    return (primary == SQLITE_CORRUPT || primary == SQLITE_NOTADB) ? 1 : 0;
}

int64_t ft_sql_prepare(int64_t handle, const uint8_t *sql, size_t len) {
    if (handle <= 0) return -1;
    sqlite3 *db = (sqlite3 *)(uintptr_t)handle;
    sqlite3_stmt *stmt = NULL;
    int rc = sqlite3_prepare_v2(db, (const char *)sql, (int)len, &stmt, NULL);
    if (rc != SQLITE_OK) {
        if (stmt) sqlite3_finalize(stmt);
        return -(int64_t)rc;
    }
    return (int64_t)(uintptr_t)stmt;
}

int64_t ft_sql_finalize(int64_t stmt_h) {
    if (stmt_h <= 0) return 0;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    return (int64_t)sqlite3_finalize(stmt);
}

int64_t ft_sql_reset(int64_t stmt_h) {
    if (stmt_h <= 0) return -1;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    return (int64_t)sqlite3_reset(stmt);
}

int64_t ft_sql_clear_bindings(int64_t stmt_h) {
    if (stmt_h <= 0) return -1;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    return (int64_t)sqlite3_clear_bindings(stmt);
}

int64_t ft_sql_bind_null(int64_t stmt_h, int64_t idx) {
    if (stmt_h <= 0) return -1;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    return (int64_t)sqlite3_bind_null(stmt, (int)idx);
}

int64_t ft_sql_bind_int64(int64_t stmt_h, int64_t idx, int64_t val) {
    if (stmt_h <= 0) return -1;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    return (int64_t)sqlite3_bind_int64(stmt, (int)idx, val);
}

int64_t ft_sql_bind_double(int64_t stmt_h, int64_t idx, double val) {
    if (stmt_h <= 0) return -1;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    return (int64_t)sqlite3_bind_double(stmt, (int)idx, val);
}

int64_t ft_sql_bind_text(int64_t stmt_h, int64_t idx, const uint8_t *val, size_t len) {
    if (stmt_h <= 0) return -1;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    const char *p = len > 0 ? (const char *)val : "";
    return (int64_t)sqlite3_bind_text(stmt, (int)idx, p, (int)len, SQLITE_TRANSIENT);
}

int64_t ft_sql_step(int64_t stmt_h) {
    if (stmt_h <= 0) return -1;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    return (int64_t)sqlite3_step(stmt);
}

int64_t ft_sql_column_type(int64_t stmt_h, int64_t col) {
    if (stmt_h <= 0) return SQLITE_NULL;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    return (int64_t)sqlite3_column_type(stmt, (int)col);
}

int64_t ft_sql_column_int64(int64_t stmt_h, int64_t col) {
    if (stmt_h <= 0) return 0;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    return (int64_t)sqlite3_column_int64(stmt, (int)col);
}

double ft_sql_column_double(int64_t stmt_h, int64_t col) {
    if (stmt_h <= 0) return 0.0;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    return sqlite3_column_double(stmt, (int)col);
}

int64_t ft_sql_column_text_len(int64_t stmt_h, int64_t col) {
    if (stmt_h <= 0) return 0;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    const unsigned char *txt = sqlite3_column_text(stmt, (int)col);
    if (!txt) return 0;
    return (int64_t)sqlite3_column_bytes(stmt, (int)col);
}

int64_t ft_sql_column_text(int64_t stmt_h, int64_t col, uint8_t *out, size_t out_len) {
    if (stmt_h <= 0) return 0;
    sqlite3_stmt *stmt = (sqlite3_stmt *)(uintptr_t)stmt_h;
    const unsigned char *txt = sqlite3_column_text(stmt, (int)col);
    if (!txt) return 0;
    int n = sqlite3_column_bytes(stmt, (int)col);
    if (n > 0 && out && out_len > 0) {
        size_t copy = (size_t)n < out_len ? (size_t)n : out_len;
        memcpy(out, txt, copy);
    }
    return (int64_t)n;
}

// -- Filesystem / OS / Crypto FFI -------------------------------------------

int64_t ft_fs_chmod(const uint8_t *path, size_t len, int64_t mode) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    int rc = chmod(buf, (mode_t)mode);
    int err = errno;
    free(buf);
    return rc < 0 ? -(int64_t)err : 0;
}

int64_t ft_fs_mkdir_0700(const uint8_t *path, size_t len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    int rc = mkdir(buf, 0700);
    int err = errno;
    free(buf);
    return rc < 0 ? -(int64_t)err : 0;
}

// Returns: 0 = ENOENT, 1 = file, 2 = dir, 3 = symlink, 4 = other, <0 = -errno
int64_t ft_fs_lstat_kind(const uint8_t *path, size_t len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    struct stat st;
    int rc = lstat(buf, &st);
    int err = errno;
    free(buf);
    if (rc < 0) {
        if (err == ENOENT) return 0;
        return -(int64_t)err;
    }
    if (S_ISLNK(st.st_mode)) return 3;
    if (S_ISDIR(st.st_mode)) return 2;
    if (S_ISREG(st.st_mode)) return 1;
    return 4;
}

int64_t ft_fs_stat_mode(const uint8_t *path, size_t len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    struct stat st;
    int rc = lstat(buf, &st);
    int err = errno;
    free(buf);
    if (rc < 0) return -(int64_t)err;
    return (int64_t)(st.st_mode & 07777);
}

int64_t ft_fs_stat_uid(const uint8_t *path, size_t len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    struct stat st;
    int rc = lstat(buf, &st);
    int err = errno;
    free(buf);
    if (rc < 0) return -(int64_t)err;
    return (int64_t)st.st_uid;
}

int64_t ft_fs_stat_size(const uint8_t *path, size_t len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    struct stat st;
    int rc = stat(buf, &st);
    int err = errno;
    free(buf);
    if (rc < 0) return -(int64_t)err;
    return (int64_t)st.st_size;
}

int64_t ft_fs_geteuid(void) {
    return (int64_t)geteuid();
}

int64_t ft_fs_getpid(void) {
    return (int64_t)getpid();
}

int64_t ft_fs_pid_alive(int64_t pid) {
    if (pid <= 0 || pid > INT_MAX) return 0;
    int rc = kill((pid_t)pid, 0);
    if (rc == 0) return 1;
    if (errno == EPERM) return 1;
    return 0;
}

int64_t ft_fs_now_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_REALTIME, &ts) != 0) return 0;
    return (int64_t)ts.tv_sec * 1000 + (int64_t)(ts.tv_nsec / 1000000);
}

int64_t ft_fs_random_bytes(uint8_t *out, size_t len) {
    size_t done = 0;
    while (done < len) {
        ssize_t n = getrandom(out + done, len - done, 0);
        if (n < 0) {
            if (errno == EINTR) continue;
            int fd = open("/dev/urandom", O_RDONLY);
            if (fd < 0) return -(int64_t)errno;
            while (done < len) {
                ssize_t r = read(fd, out + done, len - done);
                if (r <= 0) {
                    int err = errno;
                    close(fd);
                    return r < 0 ? -(int64_t)err : -EIO;
                }
                done += (size_t)r;
            }
            close(fd);
            return (int64_t)done;
        }
        done += (size_t)n;
    }
    return (int64_t)done;
}

int64_t ft_fs_realpath(const uint8_t *path, size_t len, uint8_t *out, size_t out_len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    char *resolved = realpath(buf, NULL);
    int err = errno;
    free(buf);
    if (!resolved) return -(int64_t)err;
    size_t n = strlen(resolved);
    if (out && out_len > 0) {
        size_t copy = n < out_len ? n : out_len;
        memcpy(out, resolved, copy);
    }
    free(resolved);
    return (int64_t)n;
}

static int ft_write_all_fd(int fd, const uint8_t *data, size_t len) {
    size_t done = 0;
    while (done < len) {
        ssize_t n = write(fd, data + done, len - done);
        if (n < 0) {
            if (errno == EINTR) continue;
            return errno;
        }
        done += (size_t)n;
    }
    return 0;
}

int64_t ft_fs_write_0600_new(const uint8_t *path, size_t len, const uint8_t *data, size_t data_len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    int fd = open(buf, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0) {
        int err = errno;
        free(buf);
        return -(int64_t)err;
    }
    int werr = ft_write_all_fd(fd, data, data_len);
    int cerr = close(fd) < 0 ? errno : 0;
    free(buf);
    if (werr != 0) return -(int64_t)werr;
    if (cerr != 0) return -(int64_t)cerr;
    return 0;
}

int64_t ft_fs_write_0600_atomic(const uint8_t *path, size_t len, const uint8_t *data, size_t data_len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    struct stat st;
    if (lstat(buf, &st) == 0 && S_ISLNK(st.st_mode)) {
        free(buf);
        return -ELOOP;
    }
    uint64_t seq = __sync_fetch_and_add(&ft_tmp_seq, 1);
    size_t tmp_cap = len + 64;
    char *tmp = (char *)malloc(tmp_cap);
    if (!tmp) {
        free(buf);
        return -ENOMEM;
    }
    snprintf(tmp, tmp_cap, "%s.tmp.%ld.%llu", buf, (long)getpid(), (unsigned long long)seq);
    int fd = open(tmp, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0) {
        int err = errno;
        free(tmp);
        free(buf);
        return -(int64_t)err;
    }
    int werr = ft_write_all_fd(fd, data, data_len);
    int cerr = close(fd) < 0 ? errno : 0;
    if (werr != 0 || cerr != 0) {
        unlink(tmp);
        free(tmp);
        free(buf);
        return -(int64_t)(werr != 0 ? werr : cerr);
    }
    if (rename(tmp, buf) < 0) {
        int err = errno;
        unlink(tmp);
        free(tmp);
        free(buf);
        return -(int64_t)err;
    }
    free(tmp);
    free(buf);
    return 0;
}

int64_t ft_fs_read_file(const uint8_t *path, size_t len, uint8_t *out, size_t out_len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    int fd = open(buf, O_RDONLY | O_CLOEXEC);
    int err = errno;
    free(buf);
    if (fd < 0) return -(int64_t)err;
    struct stat st;
    if (fstat(fd, &st) < 0) {
        err = errno;
        close(fd);
        return -(int64_t)err;
    }
    size_t total = (size_t)st.st_size;
    if (out && out_len > 0) {
        size_t to_read = total < out_len ? total : out_len;
        size_t done = 0;
        while (done < to_read) {
            ssize_t r = read(fd, out + done, to_read - done);
            if (r < 0) {
                if (errno == EINTR) continue;
                err = errno;
                close(fd);
                return -(int64_t)err;
            }
            if (r == 0) break;
            done += (size_t)r;
        }
    }
    close(fd);
    return (int64_t)total;
}

int64_t ft_fs_rename(const uint8_t *old_p, size_t old_len, const uint8_t *new_p, size_t new_len) {
    char *old_b = ft_dup_cstr(old_p, old_len);
    char *new_b = ft_dup_cstr(new_p, new_len);
    if (!old_b || !new_b) {
        free(old_b);
        free(new_b);
        return -ENOMEM;
    }
    int rc = rename(old_b, new_b);
    int err = errno;
    free(old_b);
    free(new_b);
    return rc < 0 ? -(int64_t)err : 0;
}

int64_t ft_fs_unlink(const uint8_t *path, size_t len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    int rc = unlink(buf);
    int err = errno;
    free(buf);
    return rc < 0 ? -(int64_t)err : 0;
}

int64_t ft_fs_symlink(const uint8_t *target, size_t tlen, const uint8_t *linkpath, size_t llen) {
    char *t = ft_dup_cstr(target, tlen);
    char *l = ft_dup_cstr(linkpath, llen);
    if (!t || !l) {
        free(t);
        free(l);
        return -ENOMEM;
    }
    int rc = symlink(t, l);
    int err = errno;
    free(t);
    free(l);
    return rc < 0 ? -(int64_t)err : 0;
}

static int ft_rm_rf_c(const char *path) {
    struct stat st;
    if (lstat(path, &st) < 0) {
        return errno == ENOENT ? 0 : -errno;
    }
    if (!S_ISDIR(st.st_mode)) {
        return unlink(path) < 0 ? -errno : 0;
    }
    DIR *d = opendir(path);
    if (!d) return -errno;
    struct dirent *ent;
    int first_err = 0;
    while ((ent = readdir(d)) != NULL) {
        if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) continue;
        size_t plen = strlen(path) + 1 + strlen(ent->d_name) + 1;
        char *child = (char *)malloc(plen);
        if (!child) {
            first_err = -ENOMEM;
            break;
        }
        snprintf(child, plen, "%s/%s", path, ent->d_name);
        int rc = ft_rm_rf_c(child);
        free(child);
        if (rc < 0 && first_err == 0) first_err = rc;
    }
    closedir(d);
    if (first_err < 0) return first_err;
    return rmdir(path) < 0 ? -errno : 0;
}

int64_t ft_fs_rm_rf(const uint8_t *path, size_t len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    int rc = ft_rm_rf_c(buf);
    free(buf);
    return (int64_t)rc;
}

int64_t ft_fs_list_dir_names(const uint8_t *path, size_t len, uint8_t *out, size_t out_len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    DIR *d = opendir(buf);
    int err = errno;
    free(buf);
    if (!d) return -(int64_t)err;
    size_t total = 0;
    struct dirent *ent;
    while ((ent = readdir(d)) != NULL) {
        if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) continue;
        size_t n = strlen(ent->d_name);
        if (total > 0) {
            if (out && total < out_len) out[total] = '\n';
            total++;
        }
        if (out && total < out_len) {
            size_t avail = out_len - total;
            size_t copy = n < avail ? n : avail;
            memcpy(out + total, ent->d_name, copy);
        }
        total += n;
    }
    closedir(d);
    return (int64_t)total;
}

// 1 = valid SQLite header, 0 = corrupt/not-a-db, -1 = missing or empty
int64_t ft_fs_is_sqlite_header(const uint8_t *path, size_t len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    int fd = open(buf, O_RDONLY | O_CLOEXEC);
    free(buf);
    if (fd < 0) return -1;
    uint8_t hdr[16];
    ssize_t n = read(fd, hdr, 16);
    struct stat st;
    int has_stat = fstat(fd, &st) == 0;
    close(fd);
    if (n == 16) {
        return memcmp(hdr, "SQLite format 3\0", 16) == 0 ? 1 : 0;
    }
    if (has_stat && st.st_size == 0) return -1;
    return 0;
}

int64_t ft_fs_flock_excl(const uint8_t *path, size_t len) {
    char *buf = ft_dup_cstr(path, len);
    if (!buf) return -ENOMEM;
    int fd = open(buf, O_WRONLY | O_CREAT | O_CLOEXEC, 0600);
    int err = errno;
    free(buf);
    if (fd < 0) return -(int64_t)err;
    if (flock(fd, LOCK_EX) < 0) {
        err = errno;
        close(fd);
        return -(int64_t)err;
    }
    return (int64_t)fd;
}

int64_t ft_fs_unlock_close(int64_t fd) {
    if (fd < 0) return 0;
    flock((int)fd, LOCK_UN);
    return close((int)fd) < 0 ? -(int64_t)errno : 0;
}

int64_t ft_fs_getenv(const uint8_t *name, size_t len, uint8_t *out, size_t out_len) {
    char *buf = ft_dup_cstr(name, len);
    if (!buf) return -ENOMEM;
    const char *v = getenv(buf);
    free(buf);
    if (!v) return -1;
    size_t n = strlen(v);
    if (out && out_len > 0) {
        size_t copy = n < out_len ? n : out_len;
        memcpy(out, v, copy);
    }
    return (int64_t)n;
}

// -- Compact SHA-256 (FIPS 180-4) -------------------------------------------

static const uint32_t FT_K[64] = {
    0x428a2f98u,0x71374491u,0xb5c0fbcfu,0xe9b5dba5u,0x3956c25bu,0x59f111f1u,0x923f82a4u,0xab1c5ed5u,
    0xd807aa98u,0x12835b01u,0x243185beu,0x550c7dc3u,0x72be5d74u,0x80deb1feu,0x9bdc06a7u,0xc19bf174u,
    0xe49b69c1u,0xefbe4786u,0x0fc19dc6u,0x240ca1ccu,0x2de92c6fu,0x4a7484aau,0x5cb0a9dcu,0x76f988dau,
    0x983e5152u,0xa831c66du,0xb00327c8u,0xbf597fc7u,0xc6e00bf3u,0xd5a79147u,0x06ca6351u,0x14292967u,
    0x27b70a85u,0x2e1b2138u,0x4d2c6dfcu,0x53380d13u,0x650a7354u,0x766a0abbu,0x81c2c92eu,0x92722c85u,
    0xa2bfe8a1u,0xa81a664bu,0xc24b8b70u,0xc76c51a3u,0xd192e819u,0xd6990624u,0xf40e3585u,0x106aa070u,
    0x19a4c116u,0x1e376c08u,0x2748774cu,0x34b0bcb5u,0x391c0cb3u,0x4ed8aa4au,0x5b9cca4fu,0x682e6ff3u,
    0x748f82eeu,0x78a5636fu,0x84c87814u,0x8cc70208u,0x90befffau,0xa4506cebu,0xbef9a3f7u,0xc67178f2u
};

static inline uint32_t ft_rotr(uint32_t x, uint32_t n) { return (x >> n) | (x << (32 - n)); }

static void ft_sha256_compress(uint32_t state[8], const uint8_t block[64]) {
    uint32_t w[64];
    for (int i = 0; i < 16; i++) {
        w[i] = ((uint32_t)block[i*4] << 24) | ((uint32_t)block[i*4+1] << 16)
             | ((uint32_t)block[i*4+2] << 8) | (uint32_t)block[i*4+3];
    }
    for (int i = 16; i < 64; i++) {
        uint32_t s0 = ft_rotr(w[i-15], 7) ^ ft_rotr(w[i-15], 18) ^ (w[i-15] >> 3);
        uint32_t s1 = ft_rotr(w[i-2], 17) ^ ft_rotr(w[i-2], 19) ^ (w[i-2] >> 10);
        w[i] = w[i-16] + s0 + w[i-7] + s1;
    }
    uint32_t a=state[0], b=state[1], c=state[2], d=state[3];
    uint32_t e=state[4], f=state[5], g=state[6], h=state[7];
    for (int i = 0; i < 64; i++) {
        uint32_t S1 = ft_rotr(e, 6) ^ ft_rotr(e, 11) ^ ft_rotr(e, 25);
        uint32_t ch = (e & f) ^ ((~e) & g);
        uint32_t temp1 = h + S1 + ch + FT_K[i] + w[i];
        uint32_t S0 = ft_rotr(a, 2) ^ ft_rotr(a, 13) ^ ft_rotr(a, 22);
        uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
        uint32_t temp2 = S0 + maj;
        h = g; g = f; f = e; e = d + temp1;
        d = c; c = b; b = a; a = temp1 + temp2;
    }
    state[0]+=a; state[1]+=b; state[2]+=c; state[3]+=d;
    state[4]+=e; state[5]+=f; state[6]+=g; state[7]+=h;
}

int64_t ft_fs_sha256_hex(const uint8_t *data, size_t len, uint8_t *out, size_t out_len) {
    if (!out || out_len < 64) return -EINVAL;
    uint32_t state[8] = {
        0x6a09e667u,0xbb67ae85u,0x3c6ef372u,0xa54ff53au,
        0x510e527fu,0x9b05688cu,0x1f83d9abu,0x5be0cd19u
    };
    size_t i = 0;
    while (i + 64 <= len) {
        ft_sha256_compress(state, data + i);
        i += 64;
    }
    uint8_t tail[128];
    memset(tail, 0, sizeof(tail));
    size_t rem = len - i;
    if (rem > 0) memcpy(tail, data + i, rem);
    tail[rem] = 0x80;
    size_t pad_len = rem < 56 ? 64 : 128;
    uint64_t bit_len = (uint64_t)len * 8u;
    for (int k = 0; k < 8; k++) {
        tail[pad_len - 1 - k] = (uint8_t)(bit_len >> (k * 8));
    }
    ft_sha256_compress(state, tail);
    if (pad_len == 128) ft_sha256_compress(state, tail + 64);
    static const char HEX[] = "0123456789abcdef";
    for (int j = 0; j < 8; j++) {
        uint32_t v = state[j];
        out[j*8 + 0] = (uint8_t)HEX[(v >> 28) & 0xF];
        out[j*8 + 1] = (uint8_t)HEX[(v >> 24) & 0xF];
        out[j*8 + 2] = (uint8_t)HEX[(v >> 20) & 0xF];
        out[j*8 + 3] = (uint8_t)HEX[(v >> 16) & 0xF];
        out[j*8 + 4] = (uint8_t)HEX[(v >> 12) & 0xF];
        out[j*8 + 5] = (uint8_t)HEX[(v >> 8) & 0xF];
        out[j*8 + 6] = (uint8_t)HEX[(v >> 4) & 0xF];
        out[j*8 + 7] = (uint8_t)HEX[v & 0xF];
    }
    return 64;
}
