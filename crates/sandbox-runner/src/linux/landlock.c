// Fixed launcher, mounted read-only and executed inside bubblewrap. This runs
// before the task environment is installed or any workspace program starts.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/landlock.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#define READ_ACCESS (LANDLOCK_ACCESS_FS_READ_FILE | LANDLOCK_ACCESS_FS_READ_DIR | LANDLOCK_ACCESS_FS_EXECUTE)
#define FILE_ACCESS (LANDLOCK_ACCESS_FS_WRITE_FILE | LANDLOCK_ACCESS_FS_TRUNCATE)
#define WRITE_ACCESS (FILE_ACCESS | LANDLOCK_ACCESS_FS_REMOVE_DIR | LANDLOCK_ACCESS_FS_REMOVE_FILE | \
    LANDLOCK_ACCESS_FS_MAKE_DIR | LANDLOCK_ACCESS_FS_MAKE_REG | LANDLOCK_ACCESS_FS_MAKE_SOCK | \
    LANDLOCK_ACCESS_FS_MAKE_FIFO | LANDLOCK_ACCESS_FS_MAKE_SYM | LANDLOCK_ACCESS_FS_REFER)
#define HANDLED_ACCESS (READ_ACCESS | WRITE_ACCESS | LANDLOCK_ACCESS_FS_MAKE_CHAR | LANDLOCK_ACCESS_FS_MAKE_BLOCK)

static void fail(const char *action) {
    fprintf(stderr, "Hilo Landlock: %s: %s\n", action, strerror(errno));
    exit(125);
}

static void allow_path(int rules, const char *path, uint64_t access, int optional) {
    int fd = open(path, O_PATH | O_CLOEXEC);
    if (fd < 0 && optional && errno == ENOENT) return;
    if (fd < 0) fail(path);
    struct stat status;
    if (fstat(fd, &status) < 0) fail(path);
    if (!S_ISDIR(status.st_mode)) access &= LANDLOCK_ACCESS_FS_READ_FILE | LANDLOCK_ACCESS_FS_EXECUTE | FILE_ACCESS;
    struct landlock_path_beneath_attr rule = { .allowed_access = access, .parent_fd = fd };
    if (syscall(SYS_landlock_add_rule, rules, LANDLOCK_RULE_PATH_BENEATH, &rule, 0) < 0) fail(path);
    close(fd);
}

static void limit(int resource, const char *value) {
    char *end;
    errno = 0;
    unsigned long long parsed = strtoull(value, &end, 10);
    if (errno || *end || !parsed || parsed >= RLIM_INFINITY) {
        errno = EINVAL;
        fail("invalid resource limit");
    }
    struct rlimit inherited;
    if (getrlimit(resource, &inherited) < 0) fail("getrlimit");
    // Never weaken a stricter ceiling inherited from the host.
    rlim_t soft = parsed < inherited.rlim_cur ? parsed : inherited.rlim_cur;
    struct rlimit ceiling = { soft, soft };
    if (setrlimit(resource, &ceiling) < 0) fail("setrlimit");
}

static void read_environment(FILE *file) {
    char *record = NULL;
    size_t capacity = 0;
    ssize_t length;
    while ((length = getdelim(&record, &capacity, '\0', file)) > 0) {
        char *separator = strchr(record, '=');
        if (!separator || record[length - 1] != '\0') {
            errno = EINVAL;
            fail("invalid task environment");
        }
        *separator = '\0';
        if (setenv(record, separator + 1, 1) < 0) fail("install task environment");
    }
    if (!feof(file)) fail("read task environment");
    free(record);
    fclose(file);
}

int main(int argc, char **argv) {
    if (argc < 4) { errno = EINVAL; fail("missing task"); }
    long abi = syscall(SYS_landlock_create_ruleset, NULL, 0, LANDLOCK_CREATE_RULESET_VERSION);
    if (abi < 0) fail("query kernel ABI");
    if (abi < 3) {
        errno = EOPNOTSUPP;
        fail("kernel ABI 3 or later is required");
    }
    struct landlock_ruleset_attr attr = { .handled_access_fs = HANDLED_ACCESS };
    int rules = syscall(SYS_landlock_create_ruleset, &attr.handled_access_fs, sizeof(attr.handled_access_fs), 0);
    if (rules < 0) fail("create ruleset");

    const char *system[] = { "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/opt", "/etc", "/proc", "/dev" };
    for (size_t i = 0; i < sizeof(system) / sizeof(*system); i++) {
        allow_path(rules, system[i], READ_ACCESS, 1);
    }
    allow_path(rules, "/dev/null", LANDLOCK_ACCESS_FS_WRITE_FILE, 0);

    int i = 2;
    for (; i + 1 < argc; i += 2) {
        const char *option = argv[i];
        if (!strcmp(option, "--")) break;
        if (!strcmp(option, "ro")) allow_path(rules, argv[i+1], READ_ACCESS, 0);
        else if (!strcmp(option, "rw")) allow_path(rules, argv[i+1], READ_ACCESS | WRITE_ACCESS, 0);
        else if (!strcmp(option, "cpu")) limit(RLIMIT_CPU, argv[i+1]);
        else if (!strcmp(option, "file")) limit(RLIMIT_FSIZE, argv[i+1]);
        else { errno = EINVAL; fail("invalid launcher argument"); }
    }
    if (i + 1 >= argc || strcmp(argv[i], "--")) { errno = EINVAL; fail("missing task"); }
    FILE *environment = fopen(argv[1], "re");
    if (!environment) fail("open task environment");
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0) fail("set no-new-privileges");
    if (syscall(SYS_landlock_restrict_self, rules, 0) < 0) fail("enforce ruleset");
    close(rules);
    read_environment(environment);
    execv(argv[i+1], argv + i + 1);
    fail("exec task");
}
