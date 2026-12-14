package main

import (
	"github.com/pion/turn/v4"
	"net"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/pion/webrtc/v4"
)

func TestLoopback(t *testing.T) {
	checkCandidates(t, message{Mode: "loopback"}, "host")
}

func TestOutboundTURN(t *testing.T) {
	listener, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	const realm = "fixture"
	server, err := turn.NewServer(turn.ServerConfig{
		Realm: realm,
		AuthHandler: func(user, domain string, src net.Addr) ([]byte, bool) {
			return turn.GenerateAuthKey(user, domain, "local-test"), user == "fixture" && domain == realm
		},
		ListenerConfigs: []turn.ListenerConfig{{
			Listener: listener, RelayAddressGenerator: &turn.RelayAddressGeneratorStatic{
				Address: "127.0.0.1", RelayAddress: net.IPv4(127, 0, 0, 1),
			},
		}},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer server.Close()
	url := "turn:" + listener.Addr().String()
	checkCandidates(t, message{Mode: "relay", ICE: []webrtc.ICEServer{{
		Username: "fixture", Credential: "local-test", URLs: []string{url + "?transport=udp", url + "?transport=tcp"},
	}}}, "relay")
}

func checkCandidates(t *testing.T, m message, kind string) {
	t.Helper()
	settings, config, err := transport(m)
	if err != nil {
		t.Fatal(err)
	}
	pc, err := webrtc.NewAPI(webrtc.WithSettingEngine(settings)).NewPeerConnection(config)
	if err != nil {
		t.Fatal(err)
	}
	defer pc.Close()
	if _, err = pc.CreateDataChannel("ctl", nil); err != nil {
		t.Fatal(err)
	}
	offer, err := pc.CreateOffer(nil)
	if err != nil {
		t.Fatal(err)
	}
	done := webrtc.GatheringCompletePromise(pc)
	if err = pc.SetLocalDescription(offer); err != nil {
		t.Fatal(err)
	}
	select {
	case <-done:
	case <-time.After(4 * time.Second):
		t.Fatal("ICE timeout")
	}
	count := 0
	for _, line := range strings.Split(pc.LocalDescription().SDP, "\r\n") {
		if strings.HasPrefix(line, "a=candidate:") {
			count++
			if strings.Fields(line)[4] != "127.0.0.1" || strings.Fields(line)[7] != kind {
				t.Fatal("non-loopback candidate")
			}
		}
	}
	if count == 0 {
		t.Fatal("missing loopback")
	}
}

func TestRelay(t *testing.T) {
	urls := []string{"turn:example.org:3478?transport=tcp", "turns:example.org:5349?transport=tcp"}
	m := message{Mode: "relay", ICE: []webrtc.ICEServer{{URLs: append(urls, "stun:example.org", "turn:example.org:3478?transport=udp")}}}
	_, config, err := transport(m)
	if err != nil || config.ICETransportPolicy != webrtc.ICETransportPolicyRelay || len(config.ICEServers) != 1 || !reflect.DeepEqual(config.ICEServers[0].URLs, urls) {
		t.Fatal("expected outbound TURN only")
	}
	for _, bad := range []message{{Mode: "relay"}, {Mode: "wifi", Address: "0.0.0.0"}, {Mode: "unknown"}} {
		if _, _, err := transport(bad); err == nil {
			t.Fatal("invalid route")
		}
	}
}

func TestCodecAndChannels(t *testing.T) {
	base := "packetization-mode=1;profile-level-id=42e01f"
	if !compatible(base, false) || compatible(base, true) || compatible(base+";max-fs=900", false) || compatible("profile-level-id=42e01f", false) {
		t.Fatal("H264 negotiation")
	}
	zero := uint16(0)
	if !validChannel("ctl", true, nil, nil) || !validChannel("move", false, &zero, nil) || validChannel("move", true, nil, nil) || validChannel("ctl", true, &zero, nil) {
		t.Fatal("channel reliability")
	}
}
