/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

/*
 * gvkdump — research kernel module for the decoder-hold investigation
 * (2026-12-14). Read-only: lists the kernel's modules and saves the
 * segments of video-decoder-related ones, decrypted as they sit in memory,
 * to ux0:data/xcloud-rust/moddump/. Changes nothing in the system.
 *
 * Loaded by GreenVita through taiHEN (taiLoadStartKernelModuleForUser),
 * never from the boot config. Kernel functions are resolved by NID at run
 * time, trying the 3.60 table and then the 3.63+ one, so the same file
 * works on either firmware; if neither resolves it only writes an error.
 */

#include <stdint.h>
#include <stdarg.h>
#include <stddef.h>

typedef int SceUID;
typedef unsigned int SceSize;

int snprintf(char *dst, unsigned int max, const char *fmt, ...);
SceUID ksceIoOpen(const char *file, int flags, int mode);
int ksceIoWrite(SceUID fd, const void *data, SceSize size);
int ksceIoClose(SceUID fd);
int ksceIoMkdir(const char *dir, int mode);
int module_get_export_func(SceUID pid, const char *modname, uint32_t libnid,
                           uint32_t funcnid, uintptr_t *func);

#define KERNEL_PID 0x10005
#define O_WRONLY 0x0002
#define O_CREAT 0x0200
#define O_TRUNC 0x0400
#define OUT_DIR "ux0:data/xcloud-rust/moddump"

typedef struct {
  SceSize size;
  unsigned int perms;
  void *vaddr;
  SceSize memsz;
  SceSize filesz;
  unsigned int res;
} SegmentInfo;

typedef struct {
  SceSize size;
  SceUID modid;
  uint16_t modattr;
  uint8_t modver[2];
  char module_name[28];
  unsigned int unk28;
  void *start_entry, *stop_entry, *exit_entry;
  void *exidx_top, *exidx_btm, *extab_top, *extab_btm;
  void *tls_init;
  SceSize tls_init_size, tls_area_size;
  char path[256];
  SegmentInfo segments[4];
  unsigned int state;
} ModuleInfo;

typedef int (*GetModuleList)(SceUID pid, int flags1, int flags2, SceUID *ids, SceSize *num);
typedef int (*GetModuleInfo)(SceUID pid, SceUID modid, ModuleInfo *info);

/* SceModulemgrForKernel: library NID, then the two function NIDs. */
static const uint32_t TABLES[2][3] = {
    {0xC445FA63, 0x97CF7B4E, 0xD269F915}, /* 3.60 */
    {0x92C9FFC2, 0xB72C75A4, 0xDAA90093}, /* 3.63+ */
};

static char report[8192];
static int report_len;

static void note(const char *fmt, ...) {
  /* The kernel's snprintf has no va_list twin exported here: format into
   * the tail with up to four integer-sized arguments. */
  va_list ap;
  va_start(ap, fmt);
  uintptr_t a = va_arg(ap, uintptr_t), b = va_arg(ap, uintptr_t);
  uintptr_t c = va_arg(ap, uintptr_t), d = va_arg(ap, uintptr_t);
  va_end(ap);
  if (report_len >= (int)sizeof(report) - 1)
    return;
  int n = snprintf(report + report_len, sizeof(report) - report_len, fmt, a, b, c, d);
  if (n > 0)
    report_len += n;
  if (report_len > (int)sizeof(report) - 1)
    report_len = sizeof(report) - 1;
}

static int write_file(const char *path, const void *data, SceSize size) {
  SceUID fd = ksceIoOpen(path, O_WRONLY | O_CREAT | O_TRUNC, 0666);
  if (fd < 0)
    return fd;
  int ret = ksceIoWrite(fd, data, size);
  ksceIoClose(fd);
  return ret;
}

static char lower(char c) { return (c >= 'A' && c <= 'Z') ? c + 32 : c; }

static int contains(const char *hay, const char *needle) {
  for (; *hay; hay++) {
    const char *h = hay, *n = needle;
    while (*h && *n && lower(*h) == *n) {
      h++;
      n++;
    }
    if (!*n)
      return 1;
  }
  return 0;
}

static int is_decoder_module(const char *name) {
  return contains(name, "avc") || contains(name, "codec") || contains(name, "videodec") ||
         contains(name, "vdec") || contains(name, "vip") || contains(name, "vene");
}

static SceUID ids[256];

int module_start(SceSize args, void *argp) {
  (void)args;
  (void)argp;
  ksceIoMkdir(OUT_DIR, 0777);

  GetModuleList get_list = 0;
  GetModuleInfo get_info = 0;
  for (int t = 0; t < 2 && !get_list; t++) {
    uintptr_t list = 0, info = 0;
    int r1 = module_get_export_func(KERNEL_PID, "SceKernelModulemgr", TABLES[t][0], TABLES[t][1], &list);
    int r2 = module_get_export_func(KERNEL_PID, "SceKernelModulemgr", TABLES[t][0], TABLES[t][2], &info);
    note("table %d (%s): list ret=%#x info ret=%#x\n", t, (uintptr_t)(t ? "3.63+" : "3.60"), r1, r2);
    if (r1 >= 0 && r2 >= 0 && list && info) {
      get_list = (GetModuleList)list;
      get_info = (GetModuleInfo)info;
    }
  }
  if (!get_list) {
    note("no module-manager table resolved; nothing dumped\n", 0, 0, 0, 0);
    write_file(OUT_DIR "/kernel-modules.txt", report, report_len);
    return 0;
  }

  SceSize num = sizeof(ids) / sizeof(ids[0]);
  int ret = get_list(KERNEL_PID, 0x7FFFFFFF, 1, ids, &num);
  note("ksceKernelGetModuleList ret=%#x count=%u\n", ret, num, 0, 0);
  for (SceSize i = 0; ret >= 0 && i < num; i++) {
    static ModuleInfo info;
    for (unsigned int k = 0; k < sizeof(info); k++)
      ((char *)&info)[k] = 0;
    info.size = sizeof(info);
    int r = get_info(KERNEL_PID, ids[i], &info);
    info.module_name[27] = 0;
    info.path[255] = 0;
    note("\nmodule %#x ret=%#x name=%s path=%s\n", ids[i], r, (uintptr_t)info.module_name,
         (uintptr_t)info.path);
    if (r < 0)
      continue;
    int dump = is_decoder_module(info.module_name) || is_decoder_module(info.path);
    for (int s = 0; s < 4; s++) {
      SegmentInfo *seg = &info.segments[s];
      if (!seg->vaddr || !seg->memsz)
        continue;
      note("  seg%d vaddr=%p memsz=%#x perms=%#x\n", s, (uintptr_t)seg->vaddr, seg->memsz, seg->perms);
      if (dump) {
        char path[160];
        snprintf(path, sizeof(path), OUT_DIR "/k-%s-seg%d-%08x.bin", info.module_name, s,
                 (unsigned int)(uintptr_t)seg->vaddr);
        int w = write_file(path, seg->vaddr, seg->memsz);
        note("    dumped ret=%#x\n", w, 0, 0, 0);
      }
    }
  }
  write_file(OUT_DIR "/kernel-modules.txt", report, report_len);
  return 0;
}

int module_stop(SceSize args, void *argp) {
  (void)args;
  (void)argp;
  return 0;
}
