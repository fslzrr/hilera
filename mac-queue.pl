#!/usr/bin/perl
# One queue for all heavy work on this Mac: builds, test runs, full checks and renders.
# One job runs at a time. The others wait in the order in which they came.
#
# This is the old tool. hilera replaced it, and README.md tells how to go back. Never use the folder of
# hilera with this tool: an old ticket there can block it.
#
# Use:
#   mac-queue "<ticket and job>" <command> [arguments]
#   mac-queue --low "<job>" <command>     goes after all normal jobs (renders)
#   mac-queue status                      shows the active job and the waiting jobs
#   mac-queue dashboard                   opens a live page: active job, waiting jobs, threads, history
#
# Put a full check in as one job: mac-queue "FER-209 check" .../check-before-push.sh <simulator id>
# A queued command that calls mac-queue again does not wait a second time.
# The place is free when the command ends, also when mac-queue is stopped.
# Each job writes events (queued, started, ended) with its thread, folder and command to a log on
# this Mac. The dashboard reads it. A problem with the log never stops a job.
use strict; use warnings;
use Fcntl qw(:flock :DEFAULT); use Time::HiRes qw(time sleep); use POSIX ':sys_wait_h'; use Cwd qw(abs_path getcwd);
$| = 1; select((select(STDERR), $| = 1)[0]);

my $dir = $ENV{MAC_QUEUE_DIR} || "/tmp/reprise-mac-queue";
mkdir $dir;
my $log = $ENV{MAC_QUEUE_LOG}
  || ($ENV{MAC_QUEUE_DIR} ? "$dir/events.jsonl" : "$ENV{HOME}/Library/Logs/reprise-mac-queue.jsonl");

# Tickets in order, without the tickets of jobs that are gone.
sub tickets {
  opendir(my $d, $dir) or die "mac-queue: cannot read $dir: $!\n";
  my @t = sort grep { /^[01]-/ } readdir $d;
  return grep {
    my ($pid) = /-(\d+)$/;
    my $live = kill(0, $pid) || $!{EPERM};
    unlink "$dir/$_" unless $live;
    $live;
  } @t;
}
sub event {
  my %e = @_;
  eval {
    require JSON::PP;
    my $line = JSON::PP->new->canonical->encode({ %e, t => time }) . "\n";
    sysopen(my $f, $log, O_WRONLY | O_APPEND | O_CREAT, 0600) or die;
    syswrite $f, $line;
    close $f;
  };
}
sub slurp { open(my $f, '<', $_[0]) or return ''; local $/; my $s = <$f>; $s //= ''; $s =~ s{\n+\z}{}; return $s; }
sub active {
  my ($pid, $since, $name) = split /\t/, slurp("$dir/active"), 3;
  return unless $pid && kill(0, $pid);
  return sprintf "%s (%d min)", $name, (time - $since) / 60;
}

if (@ARGV == 1 && $ARGV[0] eq 'status') {
  print "active: ", (active() // "nothing"), "\n";
  my $n = 0;
  print "waiting ", ++$n, ": ", slurp("$dir/$_"), "\n" for tickets();
  exit 0;
}
if (@ARGV == 1 && $ARGV[0] eq 'dashboard') {
  (my $page = abs_path($0)) =~ s{[^/]+$}{mac-queue-dashboard.py};
  $ENV{MAC_QUEUE_DIR} = $dir; $ENV{MAC_QUEUE_LOG} = $log;
  exec '/usr/bin/python3', $page; die "mac-queue: cannot run $page: $!\n";
}
my $class = 0;
if (@ARGV && $ARGV[0] eq '--low') { $class = 1; shift @ARGV; }
die "Use: mac-queue [--low] \"<job>\" <command> [arguments]  |  mac-queue status  |  mac-queue dashboard\n" if @ARGV < 2;
my $name = shift @ARGV;
my $owner = $$;
if ($ENV{MAC_QUEUE_HELD}) { exec { $ARGV[0] } @ARGV; die "mac-queue: cannot run $ARGV[0]: $!\n"; }

my $file = sprintf "%d-%017.6f-%d", $class, time, $$;
my $ticket = "$dir/$file";
open(my $t, '>', $ticket) or die "mac-queue: $!\n"; print $t "$name\n"; close $t;
my ($child, $stop, $began, $ended) = (0, 0);
event(event => 'queued', id => $file, pid => $$, name => $name, low => $class, cwd => getcwd() // '',
  command => [@ARGV], thread => $ENV{T3CODE_THREAD_ID} // '', session => $ENV{CLAUDE_CODE_SESSION_ID} // '');
END { my $c = $?;
  event(event => 'ended', id => $file, code => $c >> 8, stopped => 1) if $ticket && !$ended && $$ == $owner;
  unlink $ticket if $ticket && $$ == $owner; $? = $c; }
for my $s (qw(INT TERM HUP)) { $SIG{$s} = sub { $stop = 1; kill 'TERM', -$child if $child; }; }

open(my $lock, '>>', "$dir/lock") or die "mac-queue: $!\n";
my ($start, $told) = (time, 0);
while (1) {
  exit 143 if $stop;
  my ($first) = tickets();
  last if defined $first && $first eq $file && flock($lock, LOCK_EX | LOCK_NB);
  if (time - $told > 60) {
    my $before = 0; for (tickets()) { last if $_ eq $file; $before++; }
    print STDERR "mac-queue: \"$name\" waits. Active: ", (active() // "nothing"), ". Waiting before it: $before\n";
    $told = time;
  }
  sleep 2;
}
open(my $a, '>', "$dir/active") or die "mac-queue: $!\n"; print $a join("\t", $$, time, $name); close $a;
unlink $ticket;
printf STDERR "mac-queue: \"%s\" starts after %d s\n", $name, time - $start;
$began = time;
event(event => 'started', id => $file);
$child = fork() // die "mac-queue: $!\n";
if (!$child) {
  setpgrp(0, 0); $SIG{$_} = 'DEFAULT' for qw(INT TERM HUP);
  $ENV{MAC_QUEUE_HELD} = 1; undef $ticket;
  exec { $ARGV[0] } @ARGV or do { print STDERR "mac-queue: cannot run $ARGV[0]: $!\n"; POSIX::_exit(127); };
}
kill 'TERM', -$child if $stop;
1 while waitpid($child, 0) == -1 && $!{EINTR};
my $code = $?;
# After a stop, wait until the whole group is gone, so that the next job has a free Mac.
if ($stop) { for (1 .. 60) { last unless kill 0, -$child; sleep 1; } kill 'KILL', -$child; }
unlink "$dir/active";
printf STDERR "mac-queue: \"%s\" ends after %d s\n", $name, time - $began;
my $exit = $code & 127 ? 128 + ($code & 127) : $code >> 8;
event(event => 'ended', id => $file, code => $exit, stopped => $stop); $ended = 1;
exit $exit;
