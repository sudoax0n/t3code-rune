//! Builds only the static libraries of the pinned libghostty-vt release. Its own build always makes
//! the shared one too, which cannot be cross-compiled for Windows.

const std = @import("std");

pub fn build(b: *std.Build) void {
    const target = b.standardTargetOptions(.{});
    const ghostty = b.dependency("ghostty", .{ .target = target, .optimize = .fast, .strip = true });
    const vt = ghostty.artifact("ghostty-vt-static");
    // Rust brings its own. This one would also take over memcpy for the whole program.
    vt.bundle_compiler_rt = false;
    vt.bundle_ubsan_rt = false;
    if (target.result.os.tag == .windows) addWuffsHeaders(ghostty, vt);
    install(b, vt, "ghostty-vt.lib");
    for (vt.root_module.link_objects.items) |object| switch (object) {
        .other_step => |library| install(b, library, b.fmt("{s}.lib", .{library.name})),
        else => {},
    };
}

fn install(b: *std.Build, library: *std.Build.Step.Compile, name: []const u8) void {
    b.getInstallStep().dependOn(&b.addInstallLibFile(library.getEmittedBin(), name).step);
}

/// For Windows, Ghostty translates Wuffs with the headers of an installed SDK, and does not find
/// one it was pointed to with `--libc`. The few declarations it ships for other systems do.
fn addWuffsHeaders(ghostty: *std.Build.Dependency, vt: *std.Build.Step.Compile) void {
    const wuffs = vt.root_module.import_table.get("wuffs") orelse return;
    // Not there until Zig has fetched it, after which it runs this again.
    const translated = wuffs.import_table.get("wuffs_c") orelse return;
    const file = translated.root_source_file.?.generated.index;
    const steps = ghostty.builder.graph.generated_files.items;
    const translate = steps[@backingInt(file)].cast(std.Build.Step.Run).?;
    translate.addArgs(&.{
        "-D_byteswap_ushort=__builtin_bswap16",
        "-D_byteswap_ulong=__builtin_bswap32",
        "-D_byteswap_uint64=__builtin_bswap64",
        "-I",
    });
    translate.addDirectoryArg(ghostty.path("pkg/wuffs/include"));
}
