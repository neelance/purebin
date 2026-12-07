// Prints system information: uname, working directory, date, ids, whether
// the kernel gave it a vDSO.
#include <stdio.h>
#include <sys/auxv.h>
#include <sys/utsname.h>
#include <time.h>
#include <unistd.h>

int main(void) {
    struct utsname u;
    if (uname(&u) != 0) { perror("uname"); return 1; }
    printf("sysname:  %s\n", u.sysname);
    printf("nodename: %s\n", u.nodename);
    printf("release:  %s\n", u.release);
    printf("machine:  %s\n", u.machine);

    char cwd[256];
    if (!getcwd(cwd, sizeof cwd)) { perror("getcwd"); return 1; }
    printf("cwd:      %s\n", cwd);

    time_t now = time(NULL);
    char date[64];
    strftime(date, sizeof date, "%Y-%m-%d %H:%M %Z", localtime(&now));
    printf("date:     %s\n", date);

    printf("pid: %d, uid: %d, gid: %d\n", (int)getpid(), (int)getuid(), (int)getgid());
    printf("vdso:     %s\n", getauxval(AT_SYSINFO_EHDR) ? "mapped" : "none");
    return 0;
}
