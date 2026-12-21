# The hashes cover the same shared files that are staged into Flycast's core.
use strict;
use warnings;
use Digest::SHA;
use File::Basename qw(dirname);
use File::Copy qw(copy);
use File::Temp qw(tempfile);
use FindBin qw($RealBin);

my @shared = map { "_common/$_" } qw(
    emucap_recording_sink.cpp emucap_recording_sink.h
    emucap_atomic_file.h emucap_front_auth.h emucap_pattern.h
    emucap_native_failure.cpp emucap_native_failure.h
);

sub file_hash {
    my ($path) = @_;
    die "Expected a regular file: $path\n" if -l $path || !-f $path;
    return Digest::SHA->new(256)->addfile($path, 'b');
}

my ($mode, $path, $commit, $patchset) = @ARGV;
if ($mode eq 'digest' || $mode eq 'stage') {
    # Use relative names for globbing and the manifest, even in a checkout with spaces.
    if ($mode eq 'stage') {
        die "Missing Flycast core directory\n" unless -d $path;
        for my $file (@shared) {
            copy("$RealBin/../$file", $path) or die "Cannot stage $file: $!\n";
        }
    }
    chdir "$RealBin/.." or die "Cannot open adapter directory: $!\n";
    my @files;
    for my $pattern (qw(flycast/patches/*.patch flycast/emucap*.cpp flycast/emucap*.h)) {
        push @files, sort grep { !/_test\.[^.]+$/ } glob($pattern);
    }
    push @files, qw(flycast/emucap_sha256.c flycast/build.sh flycast/recording-build.pl), @shared;
    my $digest = Digest::SHA->new(256);
    for my $file (@files) {
        $digest->add($file, "\0", file_hash($file)->digest);
    }
    print $digest->hexdigest, "\n";
} elsif ($mode eq 'sidecar') {
    die "Invalid Flycast identity\n" unless $commit =~ /\A[a-f0-9]{40}\z/ &&
        $patchset =~ /\A[a-f0-9]{64}\z/;
    my $binary = file_hash($path)->hexdigest;
    my $dir = dirname($path);
    my ($fh, $tmp) = tempfile('.emucap-flycast-XXXXXX', DIR => $dir, UNLINK => 1);
    printf $fh qq({"binary_sha256": "%s", "commit": "%s", "patchset_sha256": "%s", "upstream": "flycast"}\n),
        $binary, $commit, $patchset or die "Cannot write Flycast build identity: $!\n";
    close $fh or die "Cannot flush Flycast build identity: $!\n";
    rename $tmp, "$dir/emucap-flycast-build.json" or die "Cannot publish Flycast build identity: $!\n";
} else {
    die "Expected digest, stage or sidecar\n";
}
