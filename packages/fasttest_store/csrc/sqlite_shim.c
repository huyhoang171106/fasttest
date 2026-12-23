#define _GNU_SOURCE
#include <errno.h>
#include <sqlite3.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

int64_t ft_sql_libversion_number(void) {
    return (int64_t)sqlite3_libversion_number();
}

int64_t ft_sql_open(const uint8_t *path, size_t len, int64_t flags) {
    char *buf = (char *)malloc(len + 1);
    if (!buf) return -1;
    memcpy(buf, path, len);
    buf[len] = '\0';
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
    char *buf = (char *)malloc(len + 1);
    if (!buf) return -ENOMEM;
    memcpy(buf, sql, len);
    buf[len] = '\0';
    char *err = NULL;
    int rc = sqlite3_exec(db, buf, NULL, NULL, &err);
    if (err) sqlite3_free(err);
    free(buf);
    return (int64_t)rc;
}

int64_t ft_fs_chmod(const uint8_t *path, size_t len, int64_t mode) {
    char *buf = (char *)malloc(len + 1);
    if (!buf) return -ENOMEM;
    memcpy(buf, path, len);
    buf[len] = '\0';
    int rc = chmod(buf, (mode_t)mode);
    int err = errno;
    free(buf);
    return rc < 0 ? -(int64_t)err : 0;
}
