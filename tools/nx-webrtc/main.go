// nx-webrtc is a one-peer transport. Only the parent owns authorization.
package main

import (
	"crypto/rand"
	"encoding/binary"
	"encoding/json"
	"errors"
	"github.com/pion/ice/v4"
	"github.com/pion/stun/v3"
	"io"
	"net"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/pion/interceptor"
	"github.com/pion/rtcp"
	"github.com/pion/rtp"
	"github.com/pion/rtp/codecs"
	"github.com/pion/sdp/v3"
	"github.com/pion/webrtc/v4"
)

type message struct {
	Mode      string                   `json:"mode,omitempty"`
	Address   string                   `json:"address,omitempty"`
	Op        string                   `json:"op"`
	SDP       string                   `json:"sdp,omitempty"`
	ICE       []webrtc.ICEServer       `json:"ice,omitempty"`
	Candidate *webrtc.ICECandidateInit `json:"candidate,omitempty"`
	Channel   string                   `json:"channel,omitempty"`
	Data      json.RawMessage          `json:"data,omitempty"`
	High      bool                     `json:"high,omitempty"`
}

var output sync.Mutex

func emit(m message) {
	output.Lock()
	defer output.Unlock()
	if json.NewEncoder(os.Stdout).Encode(m) != nil {
		os.Exit(1)
	}
}

var invalid = errors.New("invalid transport input")

// Each record is a uint32 JSON length, JSON and (for frame) uint32 AU length + Annex-B.
func read(r io.Reader, max uint32) ([]byte, error) {
	var size uint32
	if err := binary.Read(r, binary.BigEndian, &size); err != nil {
		return nil, err
	}
	if size == 0 || size > max {
		return nil, invalid
	}
	b := make([]byte, size)
	_, err := io.ReadFull(r, b)
	return b, err
}

func compatible(fmtp string, high bool) bool {
	params := map[string]string{}
	for _, field := range strings.Split(fmtp, ";") {
		k, v, _ := strings.Cut(strings.TrimSpace(field), "=")
		params[strings.ToLower(k)] = strings.ToLower(v)
	}
	id := params["profile-level-id"]
	if len(id) != 6 || id[:2] != "42" || params["packetization-mode"] != "1" {
		return false
	}
	profile, err := strconv.ParseUint(id[2:4], 16, 8)
	if err != nil || profile&0x0f != 0 {
		return false
	}
	level, err := strconv.ParseUint(id[4:], 16, 8)
	fs, br, minLevel := 2904, 2500, 31
	if high {
		fs, br, minLevel = 4320, 4000, 32
	}
	if err != nil || int(level) < minLevel {
		return false
	}
	for k, min := range map[string]int{"max-fs": fs, "max-mbps": fs * 30, "max-br": br} {
		if value, exists := params[k]; exists {
			n, e := strconv.Atoi(value)
			if e != nil || n < min {
				return false
			}
		}
	}
	return true
}

func selectCodec(offer string, high bool) (webrtc.RTPCodecParameters, error) {
	var d sdp.SessionDescription
	if err := d.Unmarshal([]byte(offer)); err != nil {
		return webrtc.RTPCodecParameters{}, invalid
	}
	for _, m := range d.MediaDescriptions {
		if m.MediaName.Media != "video" || m.MediaName.Port.Value == 0 {
			continue
		}
		for _, format := range m.MediaName.Formats {
			pt, err := strconv.ParseUint(format, 10, 7)
			if err != nil {
				continue
			}
			codec, err := d.GetCodecForPayloadType(uint8(pt))
			if err != nil || !strings.EqualFold(codec.Name, "H264") || codec.ClockRate != 90000 || !compatible(codec.Fmtp, high) {
				continue
			}
			return webrtc.RTPCodecParameters{PayloadType: webrtc.PayloadType(pt),
				RTPCodecCapability: webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeH264, ClockRate: 90000,
					SDPFmtpLine: codec.Fmtp, RTCPFeedback: []webrtc.RTCPFeedback{{Type: "nack"}, {Type: "nack", Parameter: "pli"}, {Type: "ccm", Parameter: "fir"}}}}, nil
		}
	}
	return webrtc.RTPCodecParameters{}, invalid
}

func validChannel(label string, ordered bool, retries, lifetime *uint16) bool {
	if lifetime != nil {
		return false
	}
	return label == "ctl" && ordered && retries == nil || label == "move" && !ordered && retries != nil && *retries == 0
}

func feedback(sender *webrtc.RTPSender) {
	var last time.Time
	for {
		packets, _, err := sender.ReadRTCP()
		if err != nil {
			return
		}
		for _, packet := range packets {
			switch packet.(type) {
			case *rtcp.PictureLossIndication, *rtcp.FullIntraRequest:
				if time.Since(last) >= 200*time.Millisecond {
					emit(message{Op: "idr"})
					last = time.Now()
				}
			}
		}
	}
}

func transport(m message) (webrtc.SettingEngine, webrtc.Configuration, error) {
	var settings webrtc.SettingEngine
	settings.SetICEMulticastDNSMode(ice.MulticastDNSModeDisabled)
	settings.SetNetworkTypes([]webrtc.NetworkType{webrtc.NetworkTypeUDP4})
	var config webrtc.Configuration
	switch m.Mode {
	case "relay":
		// Pion binds 0.0.0.0 for UDP TURN even with relay-only ICE.
		config.ICETransportPolicy = webrtc.ICETransportPolicyRelay
		for _, server := range m.ICE {
			var urls []string
			for _, raw := range server.URLs {
				u, err := stun.ParseURI(raw)
				if err == nil && (u.Scheme == stun.SchemeTypeTURN || u.Scheme == stun.SchemeTypeTURNS) && u.Proto == stun.ProtoTypeTCP {
					urls = append(urls, raw)
				}
			}
			if len(urls) > 0 {
				server.URLs = urls
				config.ICEServers = append(config.ICEServers, server)
			}
		}
		if len(config.ICEServers) == 0 {
			return settings, config, invalid
		}
	case "wifi":
		address := net.ParseIP(m.Address).To4()
		if address == nil || !address.IsGlobalUnicast() {
			return settings, config, invalid
		}
		settings.SetIPFilter(func(ip net.IP) bool { return ip.Equal(address) })
	case "loopback", "":
		settings.SetIncludeLoopbackCandidate(true)
		settings.SetInterfaceFilter(func(name string) bool {
			iface, err := net.InterfaceByName(name)
			return err == nil && iface.Flags&net.FlagLoopback != 0
		})
		settings.SetIPFilter(func(ip net.IP) bool { return ip.Equal(net.IPv4(127, 0, 0, 1)) })
	default:
		return settings, config, invalid
	}
	return settings, config, nil
}

func run(r io.Reader) error {
	var pc *webrtc.PeerConnection
	var track *webrtc.TrackLocalStaticRTP
	var mu sync.Mutex
	chans := map[string]*webrtc.DataChannel{}
	var seed [4]byte
	if _, err := rand.Read(seed[:]); err != nil {
		return err
	}
	timestamp := binary.BigEndian.Uint32(seed[:])
	var previous time.Time
	packetizer := rtp.NewPacketizer(1200, 0, 0, &codecs.H264Payloader{}, rtp.NewRandomSequencer(), 90000)
	for {
		data, err := read(r, 65536)
		if err != nil {
			return err
		}
		var m message
		if json.Unmarshal(data, &m) != nil || pc == nil && m.Op != "offer" {
			return invalid
		}
		switch m.Op {
		case "offer":
			if pc != nil {
				return invalid
			}
			codec, err := selectCodec(m.SDP, m.High)
			if err != nil {
				return err
			}
			engine := &webrtc.MediaEngine{}
			if err = engine.RegisterCodec(codec, webrtc.RTPCodecTypeVideo); err != nil {
				return err
			}
			reg := &interceptor.Registry{}
			if err = webrtc.RegisterDefaultInterceptors(engine, reg); err != nil {
				return err
			}
			settings, config, err := transport(m)
			if err != nil {
				return err
			}
			api := webrtc.NewAPI(webrtc.WithMediaEngine(engine), webrtc.WithInterceptorRegistry(reg), webrtc.WithSettingEngine(settings))
			pc, err = api.NewPeerConnection(config)
			if err != nil {
				return err
			}
			defer pc.Close()
			pc.OnConnectionStateChange(func(s webrtc.PeerConnectionState) {
				if s == webrtc.PeerConnectionStateFailed || s == webrtc.PeerConnectionStateDisconnected {
					emit(message{Op: "end"})
				}
			})
			pc.OnICECandidate(func(c *webrtc.ICECandidate) {
				if c != nil {
					candidate := c.ToJSON()
					emit(message{Op: "trickle", Candidate: &candidate})
				}
			})
			pc.OnDataChannel(func(dc *webrtc.DataChannel) {
				name := dc.Label()
				if !validChannel(name, dc.Ordered(), dc.MaxRetransmits(), dc.MaxPacketLifeTime()) {
					dc.Close()
					return
				}
				mu.Lock()
				if chans[name] != nil {
					mu.Unlock()
					dc.Close()
					return
				}
				chans[name] = dc
				mu.Unlock()
				dc.OnOpen(func() { emit(message{Op: "open", Channel: name}) })
				dc.OnClose(func() { emit(message{Op: "end"}) })
				dc.OnMessage(func(d webrtc.DataChannelMessage) {
					if d.IsString && len(d.Data) <= 8192 && json.Valid(d.Data) {
						emit(message{Op: "input", Channel: name, Data: d.Data})
					}
				})
			})
			if err = pc.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeOffer, SDP: m.SDP}); err != nil {
				return err
			}
			track, err = webrtc.NewTrackLocalStaticRTP(codec.RTPCodecCapability, "screen", "nx")
			if err != nil {
				return err
			}
			sender, err := pc.AddTrack(track)
			if err != nil {
				return err
			}
			go feedback(sender)
			answer, err := pc.CreateAnswer(nil)
			if err != nil {
				return err
			}
			if err = pc.SetLocalDescription(answer); err != nil {
				return err
			}
			emit(message{Op: "answer", SDP: answer.SDP})
		case "trickle":
			if m.Candidate == nil {
				return invalid
			}
			if err := pc.AddICECandidate(*m.Candidate); err != nil {
				return err
			}
		case "frame", "reply":
			mu.Lock()
			ctl := chans["ctl"]
			mu.Unlock()
			if ctl == nil || ctl.BufferedAmount() > 65536 {
				return invalid
			}
			if m.Op == "reply" {
				if err := ctl.SendText(string(m.Data)); err != nil {
					return err
				}
				continue
			}
			au, err := read(r, 2<<20)
			if err != nil {
				return err
			}
			// Focus checks pause capture. Preserve those gaps on the 90 kHz
			// clock and bind the proof to the actual outgoing RTP timestamp.
			now := time.Now()
			if !previous.IsZero() {
				timestamp += uint32(max(int64(1), now.Sub(previous).Microseconds()*90/1000))
			}
			previous = now
			packets := packetizer.Packetize(au, 0)
			if len(packets) == 0 {
				return invalid
			}
			meta, err := json.Marshal(struct {
				Type      string          `json:"type"`
				Timestamp uint32          `json:"rtpTimestamp"`
				Frame     json.RawMessage `json:"frame"`
			}{"rtc-frame", timestamp, m.Data})
			if err != nil {
				return err
			}
			if err = ctl.SendText(string(meta)); err != nil {
				return err
			}
			for _, packet := range packets {
				packet.Timestamp = timestamp
				if err = track.WriteRTP(packet); err != nil {
					return err
				}
			}
		default:
			return invalid
		}
	}
}
func main() {
	if err := run(os.Stdin); err != nil && err != io.EOF {
		os.Exit(1)
	}
}
