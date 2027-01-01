#!/usr/bin/env bash
# Looks for private data in everything git would publish: tracked files, and new files that are not ignored.
#
#   scripts/privacy-scan.sh [repository]      (default: this one)
#   scripts/privacy-scan.sh --app Atlas.app   (a built app, before you give it to anybody)
#
# In a built app it looks for the paths of the Mac that built it and for your own words: compilers write such paths into
# programs, and scripts/install.sh leaves them out.
#
# It reports home folders, mail addresses, private network addresses, keys and tokens, and your own words from
# the file .private-words (one per line, not case-sensitive; git ignores it). A find is never printed in full.
# False alarms go into scripts/privacy-allow.txt. Exit code: 0 clean, 1 something found, 2 could not scan.
# It cannot read what is inside a picture: look at screenshots yourself.
set -euo pipefail

use() {
  echo "use: scripts/privacy-scan.sh [repository | --app Atlas.app]" >&2
  exit 2
}
here="$(dirname "${BASH_SOURCE[0]}")/.."
app=""
if [ "${1:-}" = "--app" ]; then
  [ $# = 2 ] && [ -d "$2" ] || use
  app="$(cd "$2" && pwd -P)"
  repository="$here"
else
  [ $# -le 1 ] || use
  repository="${1:-$here}"
fi

# Perl comes with macOS, and one pass over all files is much faster than one grep per rule.
exec /usr/bin/perl - "$repository" "$app" <<'PERL'
use strict;
use warnings;

my ($root, $app) = @ARGV;
chdir $root or fail("there is no folder $root");

sub fail { print STDERR "privacy-scan: $_[0]\n"; exit 2 }

# The lines of a file that may be missing.
sub optional_lines {
    my ($file) = @_;
    return () unless -e $file;
    open my $in, '<:raw', $file or fail("cannot read $file");
    my @lines = <$in>;
    s/^\s+|\s+$//g for @lines;
    return @lines;
}

my @words;
my $number = 0;
for my $word (optional_lines('.private-words')) {
    $number++;
    next if $word eq '';
    utf8::decode($word);
    push @words, [ lc $word, $number ];
}

my %allowed;
for my $line (optional_lines('scripts/privacy-allow.txt')) {
    next if $line eq '' or $line =~ /^#/;
    my ($file, $reason) = split /\s+#\s*/, $line, 2;
    fail("privacy-allow.txt: '$file' needs '# reason'") unless defined $reason and $reason ne '';
    $allowed{$file} = 1;
}

my $octet = qr/(?:25[0-5]|2[0-4]\d|1?\d?\d)/;
my $private_ip = qr/(?:10\.$octet|192\.168|172\.(?:1[6-9]|2\d|3[01])|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7]))\.$octet\.$octet/;

# Each rule returns what it found in a line.
my @rules = (
    [ 'home folder', sub {
        my ($line) = @_;
        my @found;
        while ($line =~ m{(?:(?:/|\\{1,2})Users(?:/|\\{1,2})|(?<![\w.-])/home/)((?:[\w.-]|[^\x00-\x7f])+)}g) {
            my ($all, $name) = ($&, $1);
            $name =~ s/\.+$//;
            push @found, $all unless $name eq '' or $name eq 'dev' or $name eq 'Shared';
        }
        return @found;
    } ],
    [ 'mail address', sub {
        my ($line) = @_;
        my @found;
        while ($line =~ /(?<![\w.%+-])([\w.%+-]+)@((?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})(?![\w-])/g) {
            my ($all, $who, $domain) = ($&, lc $1, lc $2);
            next if $who =~ /^no-?reply$/ or $domain =~ /(?:^|\.)(?:example\.(?:com|org|net)|noreply\.github\.com)$/;
            next if "$who\@$domain" eq 'git@github.com';
            # Not addresses: a picture for sharp screens (icon@2x.png) and a package version (name@1.2.3-rc.x).
            next if $domain =~ /^\d+x\.[a-z]+$/ or $domain =~ /^\d+\.\d+\./;
            push @found, $all;
        }
        return @found;
    } ],
    [ 'private network address', sub {
        return $_[0] =~ /(?<![\d.])($private_ip)(?!\.?\d)/g;
    } ],
    [ 'private host name', sub {
        return $_[0] =~ /(?<![\w.-])((?:[A-Za-z0-9-]+\.)+(?:local|internal|lan))(?![\w-]|\.\w)/g;
    } ],
    [ 'private key or certificate', sub {
        return $_[0] =~ /(-----BEGIN [A-Z0-9 ]+-----)/g;
    } ],
    [ 'key or token', sub {
        return $_[0] =~ /(?<![\w-])(
              sk-[A-Za-z0-9_-]{20,}
            | gh[pousr]_[A-Za-z0-9]{20,} | github_pat_\w{20,} | glpat-[\w-]{18,}
            | xox[abprs]-[A-Za-z0-9-]{10,}
            | (?:AKIA|ASIA)[0-9A-Z]{16} | AIza[\w-]{30,}
            | hf_[A-Za-z0-9]{20,} | npm_[A-Za-z0-9]{30,}
            | eyJ[\w-]{10,}\.eyJ[\w-]{10,}\.[\w-]*
        )/xg;
    } ],
    [ 'value next to a key-like name', sub {
        my ($line) = @_;
        my @found;
        while ($line =~ m{
            (?: api[_-]?key | access[_-]?key | private[_-]?key | secret | token | passw(?:or)?d
              | authorization | bearer | (?<![A-Za-z])key (?![A-Za-z]) )
            [\w-]* ["']? (?: \s* (?: => | [:=] ) \s* | \s+ (?=["']) | (?<=bearer) \s+ )
            ["']? (?:bearer\s+)? ([A-Za-z0-9+/_=-]{20,}) (?![\w(]|::|\.\w)
        }xig) {
            my $value = $1;
            # Names and words have no digits to speak of; keys do.
            push @found, $value if $value =~ /[A-Za-z]/ and (() = $value =~ /\d/g) >= 3;
        }
        return @found;
    } ],
);

# Enough to find it again, not enough to use it.
sub masked {
    my ($text) = @_;
    # Of a home folder, the folder above it says which kind of path it is; only the name is hidden.
    my ($folder, $rest) = $text =~ m{^(.*(?:Users|home)[\\/]+)(.+)$} ? ($1, $2) : ('', $text);
    return $folder . substr($rest, 0, length($rest) > 8 ? 4 : 2) . '*** (' . length($rest) . ' characters)';
}

my %count;
sub report {
    my ($where, $kind, $detail) = @_;
    $count{$kind}++;
    print "$where: $kind: $detail\n";
}

sub check {
    my ($where, $line, $binary) = @_;
    for my $rule (@rules) {
        my ($kind, $find) = @$rule;
        # Random bytes of a picture or an archive look like keys and addresses; paths and mail do not.
        next if $binary and $kind ne 'home folder' and $kind ne 'mail address';
        my %seen;
        report($where, $kind, masked($_)) for grep { !$seen{$_}++ } $find->($line);
    }
    return unless @words;
    my $text = $line;
    utf8::decode($text);
    $text = lc $text;
    for (@words) {
        my ($word, $at) = @$_;
        report($where, 'private word', "the word on line $at of .private-words") if index($text, $word) >= 0;
    }
}

my @list = $app ne ''
    ? ('find', '.', '(', '-type', 'f', '-o', '-type', 'l', ')', '-print0')
    : ('git', 'ls-files', '-z', '--cached', '--others', '--exclude-standard');
if ($app ne '') {
    # Libraries that come built name the folders of the public Mac of GitHub that built them.
    my $home_folders = $rules[0][1];
    @rules = ([ 'home folder', sub {
        my ($line) = @_;
        my @found = grep { !m{/runner$} } $home_folders->($line);
        push @found, $ENV{HOME} if !@found and $ENV{HOME} !~ m{/runner$} and index($line, "$ENV{HOME}/") >= 0;
        return @found;
    } ]);
    %allowed = ();
    chdir $app or fail("there is no app $app");
}
open my $names, '-|', @list or fail("cannot run $list[0]");
my @files = do { local $/ = "\0"; my @names = <$names>; chomp @names; @names };
close $names or fail($app ne '' ? "cannot list $app" : "$root is not a git repository");
fail("$app holds no file") if $app ne '' and !@files;

my ($scanned, $skipped) = (0, 0);
for my $file (@files) {
    if ($allowed{$file}) { $skipped++; next }
    check("$file (its name)", $file, 0);
    my $content;
    if (-l $file) {
        $content = readlink $file;
    } elsif (-f $file) {
        open my $in, '<:raw', $file or fail("cannot read $file");
        local $/;
        $content = <$in>;
    } else {
        next;    # deleted, but still listed by git
    }
    $scanned++;
    my $binary = index(substr($content // '', 0, 8192), "\0") >= 0;
    my $number = 0;
    for my $line (split /\n/, $content // '') {
        $number++;
        check("$file:$number", $line, $binary);
    }
}

my $note = $skipped ? ", $skipped on the allow list" : '';
my $total = 0;
$total += $_ for values %count;
if (!$total) {
    print "privacy-scan: nothing found in $scanned files$note.\n";
    exit 0;
}
print "\nprivacy-scan: $total finds in $scanned files$note:\n";
printf "  %5d  %s\n", $count{$_}, $_ for sort keys %count;
exit 1;
PERL
