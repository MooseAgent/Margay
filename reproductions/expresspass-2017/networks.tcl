# SPDX-License-Identifier: MIT
#
# networks and flows for ExpressPass in the authors' ns-2: those of examples/expresspass_2017.rs
#
#   ns networks.tcl dumbbell <flows>
#   ns networks.tcl parking-lot <links>
#   ns networks.tcl convergence
#   ns networks.tcl fat-tree <flows>
#
# the environment has US, the microseconds to run for, ALPHA, W, DELAY, the propagation delay of
# a link of the first three in microseconds, CREDITS, the credits that a queue holds, BYTES, of
# a credit on average, and SPREAD, by how many bytes one may be shorter or longer. the file
# `trace` gets what the links between their switches carry

set ns [new Simulator]
set credits 64734895
Agent/XPass set min_credit_size_ [expr $env(BYTES) - $env(SPREAD)]
Agent/XPass set max_credit_size_ [expr $env(BYTES) + $env(SPREAD)]
Agent/XPass set max_credit_rate_ $credits
Agent/XPass set retransmit_timeout_ 0.0001
Agent/XPass set alpha_ $env(ALPHA)
Agent/XPass set w_init_ $env(W)
Queue/XPassDropTail set credit_limit_ [expr 84 * $env(CREDITS)]
Queue/XPassDropTail set data_limit_ [expr 1538 * 250]
Queue/XPassDropTail set max_tokens_ [expr 84 * 2]
Queue/XPassDropTail set token_refresh_rate_ $credits

proc link {a b delay} {
  global ns
  $ns duplex-link $a $b 10Gb $delay XPassDropTail
}

proc flow {from to id bytes start} {
  global ns
  set sender [new Agent/XPass]
  set receiver [new Agent/XPass]
  $sender set fid_ $id
  $receiver set fid_ $id
  $ns attach-agent $from $sender
  $ns attach-agent $to $receiver
  $ns connect $sender $receiver
  $ns at $start "$sender advance-bytes $bytes"
}

# LINKS links in a row between switches
proc row {links} {
  global env ns switches
  set out [open trace w]
  for {set i 0} {$i <= $links} {incr i} { lappend switches [$ns node] }
  for {set i 0} {$i < $links} {incr i} {
    set a [lindex $switches $i]
    set b [lindex $switches [expr $i + 1]]
    link $a $b $env(DELAY)us
    $ns trace-queue $a $b $out
  }
}

# a flow without end from switch A to switch B, between two hosts of its own
proc endless {a b id start} {
  global env ns switches
  set from [$ns node]
  set to [$ns node]
  link $from [lindex $switches $a] $env(DELAY)us
  link [lindex $switches $b] $to $env(DELAY)us
  flow $from $to $id 10000000000 $start
}

proc dumbbell {flows} {
  row 1
  for {set i 0} {$i < $flows} {incr i} { endless 0 1 $i 0 }
}

proc parking-lot {links} {
  row $links
  endless 0 $links 0 0
  for {set i 0} {$i < $links} {incr i} { endless $i [expr $i + 1] [expr $i + 1] 0 }
}

proc convergence {} {
  row 1
  endless 0 1 0 0
  endless 0 1 1 0.01
}

# NODE sends what is for one of the nodes TO by the links to the nodes NEXT, one by the number
# of the flow
proc route {node to next} {
  global ns
  set way [new Classifier/MultiPath]
  foreach n $next { $way installNext [[$ns link $node $n] head] }
  foreach n $to { $node add-route [$n id] $way }
}

# the paper's fat tree. FLOWS has source, destination, bytes, and start in microseconds
proc fat-tree {flows} {
  global ns
  # the routing protocol of the authors' script takes minutes to begin
  $ns rtproto Manual
  Classifier/MultiPath set symmetric_ true
  DelayLink set avoidReordering_ true
  for {set i 0} {$i < 8} {incr i} { lappend cores [$ns node] }
  for {set pod 0} {$pod < 8} {incr pod} {
    set ups {}
    set tors {}
    for {set i 0} {$i < 2} {incr i} {
      set up [$ns node]
      lappend ups $up
      for {set j $i} {$j < 8} {incr j 2} { link $up [lindex $cores $j] 4us }
    }
    for {set tor 0} {$tor < 4} {incr tor} {
      set at [$ns node]
      lappend tors $at
      foreach up $ups { link $at $up 4us }
      for {set i 0} {$i < 6} {incr i} {
        set host [$ns node]
        lappend hosts $host
        lappend rack($at) $host
        $ns simplex-link $host $at 10Gb 5us XPassDropTail
        [[$ns link $host $at] queue] set data_limit_ [expr 1538 * 1000]
        $ns simplex-link $at $host 10Gb 4us XPassDropTail
      }
    }
    lappend pods [list $ups $tors]
  }
  foreach pod $pods {
    foreach {ups tors} $pod {}
    foreach tor $tors {
      route $tor $hosts $ups
      foreach host $rack($tor) {
        route $tor $host $host
        route $host $hosts $tor
      }
    }
    for {set i 0} {$i < 2} {incr i} {
      set up [lindex $ups $i]
      set above {}
      for {set j $i} {$j < 8} {incr j 2} { lappend above [lindex $cores $j] }
      route $up $hosts $above
      foreach tor $tors {
        route $up $rack($tor) $tor
        foreach core $above { route $core $rack($tor) $up }
      }
    }
  }
  set id 0
  set in [open $flows r]
  while {[gets $in line] >= 0} {
    foreach {from to bytes start} $line {}
    flow [lindex $hosts $from] [lindex $hosts $to] $id $bytes [expr $start * 1e-6]
    incr id
  }
}

eval $argv
$ns at [expr $env(US) * 1e-6] "$ns flush-trace; exit 0"
$ns run
