# Mật mã lượng tử — Phân tích mối đe dọa hậu lượng tử

Chương này phân tích cách máy tính lượng tử sẽ ảnh hưởng đến các thành phần mật mã cơ bản được sử dụng trong GroveDB và các giao thức giao dịch được bảo vệ xây dựng trên đó (Orchard, Dash Platform). Nó bao gồm các thành phần nào dễ bị tổn thương, thành phần nào an toàn, "thu hoạch bây giờ, giải mã sau" có ý nghĩa gì đối với dữ liệu đã lưu trữ, và các chiến lược giảm thiểu nào tồn tại — bao gồm cả thiết kế KEM lai.

## Hai thuật toán lượng tử quan trọng

Chỉ có hai thuật toán lượng tử liên quan đến mật mã trong thực tế:

**Thuật toán Shor** giải quyết vấn đề logarit rời rạc (và phân tích thừa số nguyên) trong thời gian đa thức. Đối với đường cong elliptic 255 bit như Pallas, điều này yêu cầu khoảng 510 qubit logic — nhưng với chi phí sửa lỗi, yêu cầu thực tế là khoảng 4 triệu qubit vật lý. Thuật toán Shor **phá hoàn toàn** tất cả mật mã đường cong elliptic bất kể kích thước khóa.

**Thuật toán Grover** cung cấp tăng tốc bậc hai cho tìm kiếm vét cạn. Khóa đối xứng 256 bit thực tế trở thành 128 bit. Tuy nhiên, độ sâu mạch của Grover trên không gian khóa 128 bit vẫn là 2^64 phép toán lượng tử — nhiều nhà mật mã học tin rằng điều này sẽ không bao giờ thực tế trên phần cứng thực do giới hạn mất kết hợp. Grover giảm biên an toàn nhưng không phá mật mã đối xứng được tham số hóa tốt.

| Thuật toán | Mục tiêu | Tăng tốc | Tác động thực tế |
|-----------|---------|---------|------------------|
| **Shor** | ECC logarit rời rạc, phân tích RSA | Thời gian đa thức (tăng tốc theo hàm mũ so với cổ điển) | **Phá hoàn toàn** ECC |
| **Grover** | Tìm kiếm khóa đối xứng, tiền ảnh hash | Bậc hai (giảm đôi bit khóa) | 256 bit → 128 bit (vẫn an toàn) |

## Các thành phần mật mã cơ bản của GroveDB

GroveDB và giao thức bảo vệ dựa trên Orchard sử dụng kết hợp các thành phần đường cong elliptic và đối xứng/dựa trên hash. Bảng dưới đây phân loại mỗi thành phần theo tính dễ bị tổn thương lượng tử:

### Dễ bị tổn thương trước lượng tử (Thuật toán Shor — 0 bit hậu lượng tử)

| Thành phần cơ bản | Nơi sử dụng | Gì bị phá |
|-----------|-----------|-------------|
| **Pallas ECDLP** | Cam kết ghi chú (cmx), khóa tạm thời (epk/esk), khóa xem (ivk), khóa thanh toán (pk_d), dẫn xuất nullifier | Khôi phục bất kỳ khóa riêng tư nào từ đối tác công khai |
| **Thỏa thuận khóa ECDH** (Pallas) | Dẫn xuất khóa mã hóa đối xứng cho bản mã ghi chú | Khôi phục khóa xem đến từ một địa chỉ đã biết → giải mã mọi ghi chú gửi đến tài khoản đó |
| **Hash Sinsemilla** | Đường dẫn Merkle của CommitmentTree, băm trong mạch | Khả năng chống va chạm phụ thuộc vào ECDLP; suy yếu khi Pallas bị phá |
| **Halo 2 IPA** | Hệ thống chứng minh ZK (cam kết đa thức trên đường cong Pasta) | Giả mạo chứng minh cho mệnh đề sai (giả mạo, chi tiêu trái phép) |
| **Cam kết Pedersen** | Cam kết giá trị (cv_net) ẩn số tiền giao dịch | Mở một cam kết thành một giá trị khác (giả mạo chứng minh cân bằng). Số tiền vẫn ẩn: cam kết che giấu hoàn hảo |

### An toàn trước lượng tử (Thuật toán Grover — 128+ bit hậu lượng tử)

| Thành phần cơ bản | Nơi sử dụng | Bảo mật hậu lượng tử |
|-----------|-----------|----------------------|
| **Blake3** | Hash nút cây Merk, nút MMR, gốc trạng thái BulkAppendTree, tiền tố đường dẫn cây con | 128 bit tiền ảnh, 128 bit tiền ảnh thứ hai |
| **BLAKE2b-256** | KDF cho dẫn xuất khóa đối xứng, khóa mã đi, PRF^expand | 128 bit tiền ảnh |
| **ChaCha20-Poly1305** | Mã hóa enc_ciphertext và out_ciphertext (khóa 256 bit) | 128 bit tìm kiếm khóa (an toàn, nhưng đường dẫn xuất khóa qua ECDH thì không) |
| **PRF^expand** (BLAKE2b-512) | Dẫn xuất esk, rcm, psi từ rseed | 128 bit bảo mật PRF |

### Hạ tầng GroveDB: được cho là an toàn trước lượng tử theo các giả định hiện tại

Tất cả cấu trúc dữ liệu riêng của GroveDB chỉ dựa vào băm Blake3, vốn được cho là kháng lượng tử theo các giả định mật mã hiện tại:

- **Cây Merk AVL** — hash nút, combined_value_hash, lan truyền hash con
- **Cây MMR** — hash nút nội bộ, tính toán đỉnh, dẫn xuất gốc
- **BulkAppendTree** — chuỗi hash bộ đệm, gốc Merkle dày đặc, MMR kỷ nguyên
- **Gốc trạng thái CommitmentTree** — `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Tiền tố đường dẫn cây con** — Băm Blake3 các phân đoạn đường dẫn
- **Chứng minh V1** — chuỗi xác thực qua phân cấp Merk

**Không cần thay đổi dựa trên các cuộc tấn công đã biết.** Chứng minh cây Merk của GroveDB, kiểm tra tính nhất quán MMR, gốc kỷ nguyên BulkAppendTree và tất cả chuỗi xác thực chứng minh V1 được cho là vẫn an toàn trước máy tính lượng tử. Hạ tầng dựa trên hash là phần mạnh nhất của hệ thống sau lượng tử, dù các đánh giá có thể thay đổi cùng các kỹ thuật phân tích mật mã mới.

## Đe dọa hồi tố và đe dọa thời gian thực

Sự phân biệt này rất quan trọng để ưu tiên những gì cần sửa và khi nào.

**Đe dọa hồi tố** xâm phạm dữ liệu đã được lưu trữ. Kẻ tấn công ghi lại dữ liệu hôm nay và giải mã khi máy tính lượng tử khả dụng. Những đe dọa này **không thể giảm thiểu sau khi xảy ra** — khi dữ liệu đã trên chuỗi, nó không thể được mã hóa lại hoặc thu hồi.

**Đe dọa thời gian thực** chỉ ảnh hưởng đến các giao dịch được tạo trong tương lai. Kẻ tấn công có máy tính lượng tử có thể giả mạo chữ ký hoặc chứng minh, nhưng chỉ cho các giao dịch mới. Các giao dịch cũ đã được mạng xác minh và xác nhận.

| Đe dọa | Loại | Gì bị lộ | Mức độ khẩn cấp |
|--------|------|---------------|---------|
| **Giải mã ghi chú** (enc_ciphertext) | **Hồi tố** | Mọi ghi chú gửi đến một tài khoản mà kẻ tấn công biết một trong các địa chỉ của nó: địa chỉ nào, số tiền, ghi nhớ, rseed | **Cao** — lưu trữ vĩnh viễn |
| Cam kết giá trị (cv_net) | Không hồi tố | Không gì cả. Cam kết che giấu hoàn hảo, nên số tiền vẫn ẩn; chỉ tính ràng buộc của nó bị phá (xem giả mạo chữ ký ràng buộc) | Không |
| Dữ liệu khôi phục người gửi (out_ciphertext) | Không hồi tố | Không gì cả khi khóa xem đi vẫn còn bí mật: khóa của nó là một BLAKE2b PRF của `ovk`, không phải một thỏa thuận khóa | Không |
| Giả mạo ủy quyền chi tiêu | Thời gian thực | Có thể giả mạo chữ ký chi tiêu mới | Thấp — nâng cấp trước khi QC đến |
| Giả mạo chứng minh Halo 2 | Thời gian thực | Có thể giả mạo chứng minh mới (giả mạo) | Thấp — nâng cấp trước khi QC đến |
| Va chạm Sinsemilla | Thời gian thực | Có thể giả mạo đường dẫn Merkle mới | Thấp — bao hàm bởi giả mạo chứng minh |
| Giả mạo chữ ký ràng buộc | Thời gian thực | Có thể giả mạo chứng minh cân bằng mới | Thấp — nâng cấp trước khi QC đến |

### Chính xác những gì bị lộ?

**Nếu mã hóa ghi chú bị phá** (đe dọa HNDL chính):

Cuộc tấn công bắt đầu từ một địa chỉ thanh toán, không phải từ chuỗi. Một địa chỉ là `(d, pk_d)` với `pk_d = [ivk] * g_d` và `g_d = DiversifyHash(d)`. Kẻ tấn công lượng tử nắm giữ một địa chỉ của một tài khoản sẽ giải phương trình đó để tìm khóa xem đến `ivk` bằng thuật toán Shor. Với `ivk`, nó làm đúng những gì ví của chủ sở hữu làm: với mỗi ghi chú đã lưu, nó tính `[ivk] * epk`, dẫn xuất khóa đối xứng và thử giải mã `enc_ciphertext`. Mọi ghi chú gửi đến **bất kỳ** địa chỉ nào của tài khoản đó đều mở được, vì tất cả các địa chỉ đa dạng hóa của một tài khoản dùng chung một `ivk`. Điều này tiết lộ toàn bộ bản rõ ghi chú:

| Trường | Kích thước | Tiết lộ gì |
|-------|------|----------------|
| version | 1 byte | Phiên bản giao thức (không nhạy cảm) |
| diversifier | 11 bytes | Địa chỉ nào của tài khoản đã được thanh toán |
| value | 8 bytes | Số tiền giao dịch chính xác |
| rseed | 32 bytes | Tính ngẫu nhiên của ghi chú (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Dữ liệu ứng dụng, có khả năng nhận dạng |

Không có địa chỉ nào của tài khoản người nhận thì bản ghi đã lưu không cho kẻ tấn công gì để giải: `epk = [esk] * g_d` có hai ẩn số, vì cả `g_d` lẫn `pk_d` đều không được lưu, và cam kết ghi chú che giấu cả hai.

Do đó mức độ bị lộ là theo từng tài khoản, và phụ thuộc vào việc ai biết một trong các địa chỉ của tài khoản:

- **Một địa chỉ công bố**, chẳng hạn địa chỉ được bảo vệ của một hồ sơ công khai. Bất kỳ ai cũng có thể thực hiện cuộc tấn công đối với tài khoản đó.
- **Một địa chỉ đưa cho một đối tác**: một sàn giao dịch, một người bán, một liên hệ. Đối tác đó, và bất kỳ ai mà nó chuyển địa chỉ cho, đều có thể thực hiện.
- **Một địa chỉ được truyền đi dưới một thỏa thuận khóa cổ điển**, chẳng hạn một địa chỉ nằm trong một tin nhắn được mã hóa bằng trao đổi khóa đường cong elliptic. Cùng kẻ tấn công đó phá thỏa thuận khóa ấy trước rồi đọc địa chỉ.

Với một tài khoản như vậy, kẻ tấn công biết mọi khoản thanh toán đến: số tiền, ghi nhớ và địa chỉ mà nó được gửi đến. Chỉ riêng điều này thì nó không biết khi nào một ghi chú được chi tiêu. Nullifier của một ghi chú còn phụ thuộc vào khóa dẫn xuất nullifier `nk`, vốn không thể khôi phục từ một địa chỉ hay từ `ivk`. (Tiền thối mà ví gửi đến một địa chỉ dưới cùng `ivk` bị lộ như mọi ghi chú đến khác, và nó đánh dấu giao dịch tạo ra nó là của chính tài khoản.)

**Cam kết giá trị không phải là mối đe dọa hồi tố.**

`cv_net = [v]*V + [rcv]*R` là một cam kết Pedersen với `rcv` ngẫu nhiên mới. Nó che giấu hoàn hảo: với mọi số tiền ứng viên đều có một `rcv` cho ra cùng một điểm, nên việc giải logarit rời rạc chỉ cho một phương trình với hai ẩn số và không cho kẻ tấn công biết gì về `v`. Thứ mà thuật toán Shor phá là **tính ràng buộc** của cam kết: kẻ tấn công có thể mở một cam kết thành một số tiền khác, chính là việc giả mạo cân bằng thời gian thực đã liệt kê ở trên.

**Dữ liệu khôi phục người gửi cũng không phải là mối đe dọa hồi tố.**

`out_ciphertext` được mã hóa dưới một khóa dẫn xuất bằng BLAKE2b từ khóa xem đi `ovk` của người gửi, cam kết giá trị, cam kết ghi chú và `epk`. Không có thỏa thuận khóa nào tham gia, và `ovk` không có đối tác công khai, nên thuật toán Shor không có gì để tấn công. Nó chỉ mở được với người nắm giữ `ovk`.

## Cuộc tấn công "Thu hoạch Bây giờ, Giải mã Sau"

Đây là đe dọa lượng tử khẩn cấp và thực tế nhất.

**Mô hình tấn công:** Kẻ tấn công cấp nhà nước (hoặc bất kỳ bên nào có đủ bộ nhớ) ghi lại tất cả dữ liệu giao dịch được bảo vệ trên chuỗi hôm nay. Dữ liệu này có sẵn công khai trên blockchain và bất biến. Kẻ tấn công cũng thu thập các địa chỉ thanh toán ở bất cứ nơi nào chúng xuất hiện. Nó chờ một máy tính lượng tử có liên quan về mật mã (CRQC), sau đó, với mỗi tài khoản mà nó nắm giữ một địa chỉ:

```text
Step 1: Take one payment address of the account, (d, pk_d): published, received
        as a counterparty, or read from a classically encrypted message.

Step 2: Solve ECDLP on Pallas via Shor's algorithm:
        pk_d = [ivk] * g_d,  g_d = DiversifyHash(d)  →  recover ivk

Step 3: Read every stored record from the CommitmentTree BulkAppendTree:
        cmx (32) || rho (32) || cv_net (32) || epk (32) || enc_ciphertext (104) || out_ciphertext (80)

Step 4: Compute the shared secret as the recipient's wallet would:
        shared_secret = [ivk] * epk

Step 5: Derive symmetric key (BLAKE2b is quantum-safe, but input is compromised):
        K_enc = BLAKE2b-256("Zcash_OrchardKDF", shared_secret || epk)

Step 6: Try to decrypt enc_ciphertext using ChaCha20-Poly1305. It opens for
        every note sent to any address of the account:
        → version || diversifier || value || rseed || memo
```

Một lần chạy Shor cho mỗi tài khoản là đủ. Các bước 3 đến 6 là phép giải mã thử thông thường mà một ví thực hiện, và không cần máy tính lượng tử.

**Hiểu biết then chốt:** Mã hóa đối xứng (ChaCha20-Poly1305) hoàn toàn an toàn trước lượng tử. Lỗ hổng hoàn toàn nằm ở **đường dẫn dẫn xuất khóa** — khóa đối xứng được dẫn xuất từ bí mật chia sẻ ECDH, và ECDH bị phá bởi thuật toán Shor. Kẻ tấn công không phá mã hóa; họ khôi phục khóa.

**Tính hồi tố:** Cuộc tấn công này **hoàn toàn hồi tố**. Mọi ghi chú đã lưu cho một tài khoản đều trở nên đọc được khi CRQC tồn tại và người vận hành nó biết một trong các địa chỉ của tài khoản, kể cả một địa chỉ chỉ được biết đến về sau. Dữ liệu không thể được mã hóa lại hoặc bảo vệ sau đó. Đây là lý do tại sao phải giải quyết trước khi dữ liệu được lưu trữ, không phải sau đó.

## Giảm thiểu: KEM lai (ML-KEM + ECDH)

Phòng thủ chống HNDL là dẫn xuất khóa mã hóa đối xứng từ **hai cơ chế thỏa thuận khóa độc lập**, sao cho chỉ phá một cái là không đủ. Đây được gọi là KEM lai.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM là cơ chế đóng gói khóa hậu lượng tử được NIST chuẩn hóa (FIPS 203, tháng 8 năm 2024) dựa trên bài toán Học với Lỗi Mô-đun (MLWE).

| Tham số | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|-----------|-----------|-----------|------------|
| Khóa công khai (ek) | 800 bytes | **1,184 bytes** | 1,568 bytes |
| Bản mã (ct) | 768 bytes | **1,088 bytes** | 1,568 bytes |
| Bí mật chia sẻ | 32 bytes | 32 bytes | 32 bytes |
| Danh mục NIST | 1 (128 bit) | **3 (192 bit)** | 5 (256 bit) |

**ML-KEM-768** là lựa chọn được khuyến nghị — là bộ tham số được sử dụng bởi X-Wing, PQXDH của Signal và trao đổi khóa lai Chrome/Firefox TLS. Danh mục 3 cung cấp biên thoải mái chống lại những tiến bộ phân tích mật mã lưới trong tương lai.

### Cách hoạt động của sơ đồ lai

**Luồng hiện tại (dễ bị tổn thương):**

```text
Sender:
  esk = PRF(rseed, rho)                    // deterministic from note
  epk = [esk] * g_d                         // Pallas curve point
  shared_secret = [esk] * pk_d              // ECDH (broken by Shor's)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Luồng lai (kháng lượng tử):**

```text
Sender:
  esk = PRF(rseed, rho)                    // unchanged
  epk = [esk] * g_d                         // unchanged
  ss_ecdh = [esk] * pk_d                    // same ECDH

  (ct_pq, ss_pq) = ML-KEM-768.Encaps(ek_pq)  // NEW: lattice-based KEM
                                                // ek_pq from recipient's address

  K_enc = BLAKE2b(                          // MODIFIED: combines both secrets
      "DashPlatform_HybridKDF",
      ss_ecdh || ss_pq || ct_pq || epk
  )

  enc_ciphertext = ChaCha20(K_enc, note_plaintext)  // unchanged
```

**Giải mã phía người nhận:**

```text
Recipient:
  ss_ecdh = [ivk] * epk                    // same ECDH (using incoming viewing key)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NEW: KEM decapsulation
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Đảm bảo bảo mật

KEM kết hợp có bảo mật IND-CCA2 nếu **bất kỳ** KEM thành phần nào an toàn. Điều này được chứng minh chính thức bởi [Giacon, Heuer, and Poettering (2018)](https://eprint.iacr.org/2018/024) cho các bộ kết hợp KEM sử dụng PRF (BLAKE2b đủ điều kiện), và được chứng minh độc lập bởi [chứng minh bảo mật X-Wing](https://eprint.iacr.org/2024/039).

| Kịch bản | ECDH | ML-KEM | Khóa kết hợp | Trạng thái |
|----------|------|--------|-------------|--------|
| Thế giới cổ điển | An toàn | An toàn | **An toàn** | Cả hai nguyên vẹn |
| Lượng tử phá ECC | **Bị phá** | An toàn | **An toàn** | ML-KEM bảo vệ |
| Tiến bộ lưới phá ML-KEM | An toàn | **Bị phá** | **An toàn** | ECDH bảo vệ (giống như hiện tại) |
| Cả hai bị phá | Bị phá | Bị phá | **Bị phá** | Cần hai đột phá đồng thời |

Với cuộc tấn công mô tả ở trên, điều này có nghĩa là việc khôi phục `ivk` từ một địa chỉ không còn mở được gì: `K_enc` còn cần `ss_pq`, và `ss_pq` cần khóa giải đóng gói. Việc đưa ra hoặc công bố một địa chỉ không còn là rủi ro hồi tố đối với nội dung của các ghi chú được tạo theo sơ đồ lai.

Vẫn còn một mức lộ, và nó liên quan đến thời điểm các ghi chú được gửi, không phải nội dung của chúng. Một địa chỉ được tạo cho một đối tác duy nhất cho phép bất kỳ ai có được nó, vào bất kỳ thời điểm nào sau đó, tính các thẻ của nó và thấy những ghi chú đã lưu nào được gửi đến nó (xem [Địa chỉ, khả năng liên kết và phát hiện ghi chú](#addresses-linkability-and-note-detection)). Một địa chỉ công bố không có mức lộ này.

Các ghi chú được lưu trước sơ đồ lai vẫn bị lộ như trước.

### Tác động kích thước

KEM lai thêm bản mã ML-KEM-768 (1,088 bytes) vào mỗi ghi chú đã lưu và mở rộng bản mã đi để bao gồm bí mật chia sẻ ML-KEM cho khôi phục người gửi. Một thẻ phát hiện 16 byte, được giải thích trong [Địa chỉ, khả năng liên kết và phát hiện ghi chú](#addresses-linkability-and-note-detection), hoàn thiện bản ghi:

**Bản ghi lưu trữ mỗi ghi chú:**

```text
┌──────────────────────────────────────────────────────────────────┐
│  Current (312 bytes)         Hybrid (1,448 bytes)                │
│                                                                  │
│  cmx:             32         cmx:              32                │
│  rho:             32         rho:              32                │
│  cv_net:          32         cv_net:           32                │
│  epk:             32         epk:              32                │
│  enc_ciphertext: 104         ct_pq:         1,088  ← NEW         │
│  out_ciphertext:  80         tag:              16  ← NEW         │
│                              enc_ciphertext:  104                │
│                              out_ciphertext:  112  ← +32         │
│  ─────────────────           ──────────────────────              │
│  Total:          312         Total:          1,448  (4.6x)       │
└──────────────────────────────────────────────────────────────────┘
```

**Lưu trữ theo quy mô:**

| Số ghi chú | Hiện tại (312 B) | Lai (1,448 B) | Chênh lệch |
|-------|----------------|------------------|-------|
| 100,000 | 29.8 MB | 138 MB | +108 MB |
| 1,000,000 | 298 MB | 1.35 GB | +1.06 GB |
| 10,000,000 | 2.91 GB | 13.5 GB | +10.6 GB |

**Kích thước địa chỉ:**

```text
Current:  diversifier (11) + pk_d (32) = 43 bytes
Hybrid:   diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

Khóa công khai ML-KEM 1,184 byte phải được bao gồm trong địa chỉ để người gửi có thể thực hiện đóng gói. Với khoảng 1,960 ký tự Bech32m, điều này lớn nhưng vẫn vừa với mã QR (tối đa ~2,953 ký tự chữ số). Địa chỉ cũng cho biết nó là địa chỉ công bố hay địa chỉ đối tác, điều quyết định cách người gửi điền thẻ.

### Quản lý khóa

Mọi cặp khóa ML-KEM đều được dẫn xuất tất định từ khóa chi tiêu, thông qua một gốc duy nhất. Một tài khoản có nhiều hơn một cặp khóa; phần tiếp theo giải thích lý do.

```text
SpendingKey (sk) [32 bytes]
  |
  +-> ... (all existing Orchard key derivation unchanged)
  |
  +-> kem_root = PRF^expand(sk, [T_KEM])[0..32]
        |
        +-> account key:       d || z = PRF^expand(kem_root, [0x00])
        +-> counterparty key:  d || z = PRF^expand(kem_root, [0x01] || context)
              |
              +-> (ek_pq, dk_pq) = ML-KEM-768.KeyGen(d, z)
                    ek_pq: 1,184 bytes (public, included in the address)
                    dk_pq: 2,400 bytes (private, rebuilt from d || z when needed)
```

`PRF^expand` trả về 64 byte, đúng bằng hạt giống `d || z` mà quá trình sinh khóa FIPS 203 nhận vào. `context` là 32 byte đặt tên cho một mối quan hệ đối tác. Ứng dụng chọn nó, và nó phải là thứ mà một ví được khôi phục có thể tính lại từ dữ liệu mà ví vẫn đọc được.

`T_KEM` là một byte miền chưa được gán. Nó phải là một byte mà `PRF^expand` chưa sử dụng. Một phiên bản trước của chương này dùng `0x09` và `0x0A`; `0x09` đã bị chiếm, nó dẫn xuất `psi` từ `rseed`.

**Không cần thay đổi sao lưu.** Cụm từ hạt giống 24 từ hiện tại bao gồm mọi khóa ML-KEM vì tất cả chúng đều được dẫn xuất tất định từ khóa chi tiêu. Khôi phục ví hoạt động như trước, miễn là mỗi `context` có thể được tính lại.

**Khóa xem.** Một thiết bị chỉ theo dõi các khoản thanh toán cần `kem_root`, 32 byte, bên cạnh khóa xem đến. Từ `kem_root` thiết bị dựng lại khóa giải đóng gói của tài khoản. Với một khóa đối tác, nó còn cần `context` của đối tác đó: hoặc nó đọc được dữ liệu mà ví dùng để tính `context`, hoặc ví giao các context cho nó. Không có `context`, thiết bị không thể dẫn xuất khóa hay thẻ của đối tác đó, và không thấy các khoản thanh toán đó.

### Địa chỉ, khả năng liên kết và phát hiện ghi chú {#addresses-linkability-and-note-detection}

#### Vấn đề

Orchard cho một tài khoản số lượng địa chỉ tùy ý mà không thể phân biệt với nhau. Một địa chỉ là `(d, pk_d)` với `pk_d = [ivk] * g_d`: cùng một bí mật áp dụng lên một điểm cơ sở khác nhau cho mỗi diversifier `d`. Không ai thiếu `ivk` có thể biết hai địa chỉ như vậy thuộc về cùng nhau, và ví tìm các khoản thanh toán đến tất cả chúng bằng một lần giải mã thử cho mỗi ghi chú.

ML-KEM không có phép toán như vậy. Một khóa giải đóng gói chỉ có một khóa đóng gói. Nếu mọi địa chỉ của một tài khoản mang cùng `ek_pq`, bất kỳ ai nắm giữ hai địa chỉ của tài khoản đều có thể liên kết chúng bằng cách so sánh 1,184 byte đó.

Quy mô của vấn đề đó:

- **Không có gì xuất hiện trên chuỗi.** Các bản ghi của hồ không chứa địa chỉ, và một bản mã ML-KEM được kỳ vọng không nhận dạng được khóa mà nó được tạo cho. Thuộc tính đó (tính ẩn danh, hay quyền riêng tư của khóa) đã được chứng minh cho Kyber vòng 3 bởi [Maram and Xagawa](https://eprint.iacr.org/2022/1696). Chúng tôi chưa biết chứng minh nào được công bố cho sơ đồ FIPS 203 cuối cùng.
- **Chỉ những người nắm giữ hai địa chỉ mới có thể liên kết chúng.** Một người bán và một sàn giao dịch so sánh các địa chỉ mà cùng một khách hàng đưa cho họ là trường hợp điển hình.
- **Đây chỉ là tổn thất trước kẻ tấn công cổ điển.** Kẻ tấn công lượng tử nắm giữ hai địa chỉ đã liên kết được chúng ngay hiện nay: nó khôi phục `ivk` từ một địa chỉ và kiểm tra `pk_d' = [ivk] * g_d'` trên địa chỉ kia.

#### Thiết kế đề xuất: một khóa cho mỗi đối tác, tìm bằng thẻ

Một địa chỉ mang khóa ML-KEM riêng của nó, và khóa phụ thuộc vào việc địa chỉ dành cho ai.

| Loại địa chỉ | Khóa ML-KEM | Ai có thể nắm giữ | Ví tìm ghi chú của nó bằng cách nào |
|-----------------|-----------|-----------------|--------------------------------|
| **Công bố** | Khóa của tài khoản | Bất kỳ ai | Bằng giải mã thử |
| **Đối tác** | Một cặp khóa mới cho đối tác này, từ `context` | Một đối tác | Bằng thẻ của ghi chú |

Tiền thối được gửi đến một địa chỉ của chính ví dưới khóa của tài khoản, và được tìm thấy bằng cùng phép giải mã thử.

Hai địa chỉ đối tác của một tài khoản, được tạo cho các context khác nhau, không chia sẻ gì có thể so sánh: các `pk_d` của chúng không thể liên kết như hiện nay, và các `ek_pq` của chúng là các khóa độc lập. Hai địa chỉ được tạo cho cùng một `context` mang cùng một `ek_pq`, đó là lý do một `context` đặt tên cho một mối quan hệ và không bao giờ được dùng lại cho mối quan hệ khác. Định dạng địa chỉ có cùng 1,227 byte cho mọi loại. Kiểu địa chỉ cho biết nó thuộc loại nào, vì người gửi xử lý thẻ khác nhau.

Các khóa độc lập có một cái giá: không có khóa giải đóng gói đơn lẻ nào mở được mọi ghi chú, nên ví phải biết một ghi chú được tạo cho khóa nào trước khi thử. Đó là mục đích của thẻ.

**Thẻ.** Mỗi ghi chú đã lưu mang một thẻ 16 byte ở dạng rõ.

```text
Counterparty address (sender and recipient both hold ek_pq):
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Published address, change, and dummy notes:
  tag   = 16 random bytes
```

Người gửi dùng mỗi `n` một lần rồi chuyển sang giá trị tiếp theo. Cả hai bên làm việc với cùng một kích thước cửa sổ `W`, một hằng số của giao thức:

- Người gửi không bao giờ dùng một `n` vượt quá `n` cao nhất trong các ghi chú đã lưu của chính nó từ `W` trở lên. Một ghi chú đã lưu là của chính người gửi khi `out_ciphertext` của nó mở được dưới khóa xem đi của người gửi; một thẻ khớp là không đủ, vì bất kỳ ai cũng có thể sao chép một thẻ.
- Người nhận giữ, cho mỗi khóa đối tác, các thẻ đến `W` vượt quá `n` cao nhất đã giải mã được, trong một bảng tra cứu.

Người nhận giải mã mọi ghi chú mà người gửi đếm, và có thể nhiều hơn, vì bất kỳ ai khác nắm giữ địa chỉ cũng có thể thanh toán đến nó và người gửi không đếm những ghi chú đó. Do đó `n` cao nhất mà người nhận đã giải mã không bao giờ thấp hơn của người gửi, nên mọi thẻ mà một người gửi trung thực có thể dùng đều có trong bảng của người nhận, miễn là người nhận đọc các ghi chú đã lưu theo thứ tự (xem các quy tắc bên dưới).

```text
For each stored note:
  ss_ecdh = [ivk] * epk                   // once; it does not depend on the ML-KEM key
  1. Look the tag up. On a hit the table names the counterparty key:
       ss_pq = ML-KEM-768.Decaps(dk_pq of that counterparty, ct_pq)
       decrypt; on success extend that counterparty's window.
  2. With no hit, or if that did not decrypt, try the account's key:
       ss_pq = ML-KEM-768.Decaps(dk_pq of the account, ct_pq)
       decrypt.
```

Các quy tắc mà thiết kế phụ thuộc vào:

- **Mọi ghi chú đều mang thẻ.** Một ghi chú không có thẻ sẽ nổi bật. Khoản thanh toán đến một địa chỉ công bố, tiền thối và ghi chú giả mang các byte ngẫu nhiên.
- **Người gửi dùng một thẻ một lần.** Hai ghi chú có cùng thẻ trông có liên quan. Đây là nghĩa vụ của người gửi mà không gì cưỡng chế, và một bộ đếm không phải lúc nào cũng giữ được nó; các trường hợp được liệt kê bên dưới.
- **Một lần khớp mà không giải mã được không thay đổi gì.** Bất kỳ ai cũng có thể sao chép một thẻ đã thấy lên một ghi chú của chính mình, nên chỉ một ghi chú giải mã được mới dịch chuyển cửa sổ. Bảng giữ lại các thẻ đã dùng, nên một ghi chú lặp lại một thẻ vẫn được tìm thấy.
- **Một ghi chú vượt ngoài cửa sổ sẽ bị bỏ sót.** Đó là lý do giới hạn của người gửi và bảng của người nhận dùng cùng `W`.
- **Người nhận đọc các ghi chú đã lưu theo thứ tự chúng được lưu.** Giới hạn của người gửi chỉ đếm các ghi chú đã được lưu, nên ghi chú cho phép một `n` cao hơn luôn được lưu trước ghi chú dùng `n` đó. Một ví quét theo thứ tự khác, chẳng hạn mới nhất trước, phải thử lại các ghi chú nó chưa mở được mỗi khi một cửa sổ dịch chuyển.
- **Ví so khớp thẻ cục bộ.** Một ví hỏi máy chủ về các ghi chú có những thẻ cho trước sẽ cho máy chủ đó biết những ghi chú nào là của nó.
- **Một địa chỉ đối tác chỉ đưa cho một đối tác.** Bất kỳ ai nắm giữ nó đều có thể tính các thẻ của nó và do đó nhận ra mọi khoản thanh toán đến nó.
- **Một địa chỉ đối tác được truyền qua một kênh hậu lượng tử.** Ai đọc được nó trên đường truyền cũng biết các thẻ của nó.
- **Thẻ và `ct_pq` được bao phủ bởi hash chữ ký của bundle**, như các bản mã hiện nay, nên không cái nào có thể bị thay đổi trên đường truyền.

Một người gửi được khôi phục từ hạt giống không có bản ghi nào về các `n` nó đã dùng. Nó tính `tag_0, tag_1, ...` cho địa chỉ và tìm từng thẻ trong các ghi chú đã lưu, chỉ đếm một ghi chú khi đó là ghi chú của chính nó. Việc tìm kiếm kết thúc sau `W` bộ đếm liên tiếp không có ghi chú nào như vậy: giới hạn của người gửi có nghĩa là không khoảng trống nào giữa hai ghi chú đã lưu của nó có thể dài như vậy. Sau đó người gửi tiếp tục từ một biên cố định vượt quá `n` cao nhất mà nó tìm thấy. Biên này cần thiết vì một giao dịch gửi trước khi khôi phục có thể vẫn đang chờ, và thẻ của nó chưa hiển thị. Biên tối đa là `W - 2`, giữ người gửi trong giới hạn của nó.

Một bộ đếm không thể loại trừ mọi sự lặp lại. Cùng một `n` được chọn hai lần khi:

- hai thiết bị của một người gửi thanh toán cho cùng một đối tác trong khi khoản thanh toán của một thiết bị vẫn đang chờ, hoặc chưa được thiết bị kia thấy;
- một người gửi được khôi phục có nhiều giao dịch đang chờ hơn mức biên cho phép;
- một người gửi được khôi phục lần thứ hai, hoặc trên thiết bị thứ hai, trong khi một khoản thanh toán thực hiện từ lần khôi phục đầu tiên vẫn đang chờ. Việc tìm kiếm tìm thấy cùng `n` cao nhất và biên cố định dẫn đến cùng lựa chọn, nên chỉ một khoản thanh toán đang chờ là đủ.

Một thẻ lặp lại không làm mất khoản thanh toán: người nhận tìm thấy cả hai ghi chú. Với người quan sát, nó gợi ý rằng hai ghi chú có liên quan, cùng người gửi và cùng đối tác, mà không cho thấy họ là ai. Đó không phải là bằng chứng, vì bất kỳ ai cũng có thể sao chép một thẻ đã thấy lên một ghi chú của chính mình. Một thẻ gắn với ghi chú, được mô tả trong phần các phương án thay thế, không thể lặp lại.

Thẻ là trường 16 byte của bản ghi đã lưu được trình bày trong phần Tác động kích thước.

#### Mỗi bên có thể biết được gì

| Ai | Biết được gì |
|-----|----------------|
| Người quan sát chuỗi | Không gì từ một ghi chú đơn lẻ: một thẻ trông ngẫu nhiên, và bản mã không nhận dạng được khóa của nó (tùy thuộc vào chứng minh tính ẩn danh ở trên). Hai ghi chú có cùng thẻ gợi ý rằng chúng có liên quan |
| Một đối tác | Những ghi chú nào được gửi đến địa chỉ mà nó được đưa: các khoản thanh toán của chính nó |
| Một người khác có được một địa chỉ đối tác | Những ghi chú nào được gửi đến địa chỉ đó, và khi nào. Không phải nội dung của chúng |
| Hai đối tác so sánh địa chỉ của họ | Không gì, về mặt cổ điển. Kẻ tấn công lượng tử liên kết chúng thông qua `ivk`, như hiện nay |
| Bất kỳ ai nắm giữ địa chỉ công bố | Cách thanh toán cho nó. Không phải những ghi chú nào đã đến nó |
| Kẻ tấn công lượng tử nắm giữ bất kỳ địa chỉ nào | `ivk`. Riêng nó không còn mở được ghi chú nào, vì mọi khóa còn cần `ss_pq` |

#### Chi phí quét

Các số liệu này áp dụng các ước tính theo từng bước của phần tiếp theo cho mỗi thiết kế. Chúng là phép tính trên các ước tính, không phải số đo.

| Thiết kế | Công việc mỗi ghi chú đã lưu | 100,000 ghi chú |
|--------|---------------------|---------------|
| Hiện nay | 1 ECDH | ~10 giây |
| Một khóa cho mỗi tài khoản | 1 ECDH + 1 Decaps | ~14 giây |
| Khóa cho mỗi đối tác, có thẻ | 1 lần tra cứu + 1 ECDH + 1 Decaps | ~14 giây |
| Khóa cho mỗi đối tác, không có thẻ, 50 đối tác | 1 ECDH + 50 Decaps | ~3.5 phút |
| Tài khoản cho mỗi đối tác, không có thẻ, 50 đối tác | 50 ECDH + 50 Decaps | ~12 phút |

Với thẻ, số lượng đối tác không ảnh hưởng đến chi phí. Hàng này tính một lần giải đóng gói cho mỗi ghi chú. Một ghi chú sao chép một thẻ đã biết mà không giải mã được tốn thêm một lần, khoảng 40 us, vì khi đó ví thử thêm khóa của tài khoản; ECDH không được lặp lại. Ai làm điều này phải trả phí cho một ghi chú mỗi lần.

#### Các phương án đã cân nhắc

- **Một khóa cho mỗi tài khoản.** Thiết kế đơn giản nhất, và là điều chương này đề xuất ban đầu. Người nắm giữ hai địa chỉ có thể liên kết chúng. Điều đó chấp nhận được khi mọi địa chỉ của một tài khoản vốn đã được biết là thuộc về một chủ sở hữu.
- **Một tài khoản cho mỗi đối tác.** Không có gì được chia sẻ, kể cả `ivk`, nên các địa chỉ cũng không thể liên kết trước kẻ tấn công lượng tử. Nó nhân bội lượng vật liệu khóa, cần thẻ hoặc một lần giải mã thử cho mỗi tài khoản, và một khoản thanh toán dùng các ghi chú nhận từ hai đối tác cần hai khóa chi tiêu trong một bundle.
- **Một thẻ gắn với ghi chú, không phải với bộ đếm.** `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`, với `rho` của chính ghi chú, được lưu bên cạnh nó. Một `rho` là nullifier được tiết lộ bởi action của ghi chú, nên nó không lặp lại chừng nào hồ còn ghi lại nullifier của mọi action, kể cả các chi tiêu giả của các bundle chỉ có đầu ra (Dash Platform làm vậy từ phiên bản giao thức 14). Khi đó người gửi không giữ bộ đếm, một thẻ không thể xuất hiện hai lần, và một thẻ bị sao chép lên ghi chú khác không khớp với gì. Cái giá là người nhận không còn tra cứu được thẻ: với mỗi ghi chú đã lưu, nó tính một hash cho mỗi khóa đối tác. Với ~0.5 us cho mỗi BLAKE2b mà phần tiếp theo giả định, đó là ~25 us mỗi ghi chú cho 50 đối tác và ~500 us cho 1,000 đối tác, so với ~141 us cho giải mã thử. Bộ đếm giữ cho việc quét không phụ thuộc vào số lượng đối tác; thẻ gắn với ghi chú giữ cho người gửi không cần trạng thái và loại trừ sự lặp lại.
- **Nhiều khóa đóng gói cho một khóa giải đóng gói.** Đây sẽ là đa dạng hóa thực sự. ML-KEM như đã chuẩn hóa không cung cấp điều này, và chúng tôi không tìm thấy cấu trúc nào đã được công bố, nên thiết kế không dựa vào nó.

Thiết kế Tachyon của Zcash đi theo cùng hướng: một địa chỉ là một khóa thanh toán cộng một khóa đóng gói ML-KEM, được tạo mới cho mỗi người gửi, và ghi chú được phát hiện bằng thẻ (xem [bài viết về Tachyon](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Ví dụ: DashPay

Một yêu cầu liên hệ DashPay vốn đã mang một địa chỉ được bảo vệ chỉ dành riêng cho liên hệ đó, được dẫn xuất từ khóa duy nhất của yêu cầu. Một hash của cùng khóa duy nhất đó có thể dùng làm `context`, và yêu cầu mang địa chỉ đối tác cùng khóa ML-KEM của nó. Khi đó việc mã hóa của chính yêu cầu phải là hậu lượng tử, điều mà trao đổi khóa secp256k1 của DIP-15 không đáp ứng. Địa chỉ được bảo vệ của một hồ sơ công khai là một địa chỉ công bố.

#### Câu hỏi mở

- Tính ẩn danh của bản mã ML-KEM theo FIPS 203, như đã nêu ở trên.
- Thẻ đi theo bộ đếm hay gắn với ghi chú. Với bộ đếm: làm thế nào một người gửi có nhiều thiết bị tránh dùng một `n` hai lần.
- Kích thước thẻ, kích thước cửa sổ `W` và biên sau khi khôi phục.
- Một thiết bị chỉ theo dõi được giao gì: `kem_root` và các context, hay chỉ hạt giống của một số khóa.
- Các bộ phân tách miền.

Chưa có điều nào trong số này được một nhà mật mã học xem xét.

### Hiệu suất giải mã thử

| Bước | Hiện tại | Lai | Chênh lệch |
|------|---------|--------|-------|
| Pallas ECDH | ~100 us | ~100 us | — |
| ML-KEM-768 Decaps | — | ~40 us | +40 us |
| BLAKE2b KDF | ~0.5 us | ~1 us | — |
| ChaCha20 (52 bytes) | ~0.1 us | ~0.1 us | — |
| **Tổng mỗi ghi chú** | **~101 us** | **~141 us** | **+40% chi phí thêm** |

Quét 100,000 ghi chú: ~10.1 giây → ~14.1 giây. Chi phí thêm có ý nghĩa nhưng không cản trở. Giải đóng gói ML-KEM là thời gian hằng số không có lợi thế theo lô (không giống phép toán đường cong elliptic), nên nó tăng tuyến tính.

### Tác động lên mạch ZK

**Không có.** KEM lai hoàn toàn nằm trong tầng vận chuyển/mã hóa. Mạch Halo 2 chứng minh sự tồn tại ghi chú, tính đúng nullifier và cân bằng giá trị — nó không chứng minh bất cứ điều gì về mã hóa. Không thay đổi khóa chứng minh, khóa xác minh hoặc ràng buộc mạch.

### So sánh với ngành

| Hệ thống | Cách tiếp cận | Trạng thái |
|--------|----------|--------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, bắt buộc cho tất cả người dùng | **Đã triển khai** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 trao đổi khóa lai | **Đã triển khai** (2024) |
| **X-Wing** (bản nháp IETF) | X25519 + ML-KEM-768, bộ kết hợp chuyên dụng | Bản nháp tiêu chuẩn |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005): khả năng khôi phục quỹ trước lượng tử trong một hồ mới, không bảo vệ nội dung ghi chú. Tachyon: một địa chỉ cho mỗi người gửi, mỗi địa chỉ có khóa ML-KEM riêng | ZIP 2005 đã hoàn tất; Tachyon đang thiết kế |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (đề xuất) | Giai đoạn thiết kế |

## Khi nào triển khai

### Câu hỏi về lịch trình

- **Trạng thái hiện tại (2026):** Không có máy tính lượng tử nào có thể phá ECC 255 bit. Phân tích thừa số lượng tử lớn nhất được chứng minh: ~50 bit. Khoảng cách: nhiều bậc độ lớn.
- **Ngắn hạn (2030-2035):** Lộ trình phần cứng từ IBM, Google, Quantinuum nhắm tới hàng triệu qubit. Các triển khai ML-KEM và bộ tham số sẽ đã trưởng thành.
- **Trung hạn (2035-2050):** Hầu hết các ước tính đặt CRQC đến trong khung thời gian này. Dữ liệu HNDL thu thập hôm nay có nguy cơ.
- **Dài hạn (2050+):** Đồng thuận giữa các nhà mật mã học: máy tính lượng tử quy mô lớn là vấn đề "khi nào", không phải "nếu".

### Chiến lược khuyến nghị

**1. Thiết kế cho khả năng nâng cấp ngay bây giờ.** Đảm bảo định dạng bản ghi lưu trữ, cấu trúc `TransmittedNoteCiphertext` và bố cục mục nhập BulkAppendTree có phiên bản và có thể mở rộng. Điều này có chi phí thấp và bảo toàn tùy chọn thêm bản mã KEM lai và thẻ phát hiện sau này.

**2. Triển khai KEM lai khi sẵn sàng, bắt buộc.** Không cung cấp hai hồ (cổ điển và lai). Chia tập ẩn danh làm mất mục đích của giao dịch được bảo vệ — người dùng ẩn trong nhóm nhỏ hơn ít riêng tư hơn, không phải nhiều hơn. Khi triển khai, mọi ghi chú sử dụng sơ đồ lai và mang một thẻ.

**3. Nhắm tới khung thời gian 2028-2030.** Điều này trước bất kỳ mối đe dọa lượng tử thực tế nào nhưng sau khi các triển khai ML-KEM và kích thước tham số đã ổn định. Nó cũng cho phép học hỏi từ kinh nghiệm triển khai của Zcash và Signal.

**4. Theo dõi các sự kiện kích hoạt:**
- NIST hoặc NSA áp đặt thời hạn di chuyển hậu lượng tử
- Tiến bộ đáng kể trong phần cứng lượng tử (>100,000 qubit vật lý với sửa lỗi)
- Tiến bộ phân tích mật mã chống lại các bài toán lưới (sẽ ảnh hưởng đến lựa chọn ML-KEM)

### Những gì không cần hành động khẩn cấp

| Thành phần | Tại sao có thể đợi |
|-----------|----------------|
| Chữ ký ủy quyền chi tiêu | Giả mạo là thời gian thực, không hồi tố. Nâng cấp lên ML-DSA/SLH-DSA trước khi CRQC đến. |
| Hệ thống chứng minh Halo 2 | Giả mạo chứng minh là thời gian thực. Di chuyển sang hệ thống dựa trên STARK khi cần. |
| Khả năng chống va chạm Sinsemilla | Chỉ hữu ích cho các cuộc tấn công mới, không hồi tố. Bao hàm bởi việc di chuyển hệ thống chứng minh. |
| Cam kết giá trị | Tính che giấu của chúng không dựa trên giả định độ khó nào, nên số tiền vẫn ẩn. Chỉ tính ràng buộc bị phá, và đó là thời gian thực. Bao hàm bởi việc di chuyển hệ thống chứng minh. |
| Hạ tầng GroveDB Merk/MMR/Blake3 | **Đã an toàn trước lượng tử** theo các giả định mật mã hiện tại. Không cần hành động dựa trên các cuộc tấn công đã biết. |

## Tham chiếu các phương án thay thế hậu lượng tử

### Cho mã hóa (thay thế ECDH)

| Sơ đồ | Loại | Khóa công khai | Bản mã | Danh mục NIST | Ghi chú |
|--------|------|-----------|-----------|---------------|-------|
| ML-KEM-768 | Lattice (MLWE) | 1,184 B | 1,088 B | 3 (192 bit) | FIPS 203, tiêu chuẩn ngành |
| ML-KEM-512 | Lattice (MLWE) | 800 B | 768 B | 1 (128 bit) | Nhỏ hơn, biên thấp hơn |
| ML-KEM-1024 | Lattice (MLWE) | 1,568 B | 1,568 B | 5 (256 bit) | Quá mức cho lai |

### Cho chữ ký (thay thế RedPallas/Schnorr)

| Sơ đồ | Loại | Khóa công khai | Chữ ký | Danh mục NIST | Ghi chú |
|--------|------|-----------|----------|---------------|-------|
| ML-DSA-65 (Dilithium) | Lattice | 1,952 B | 3,293 B | 3 | FIPS 204, nhanh |
| SLH-DSA (SPHINCS+) | Dựa trên hash | 32-64 B | 7,856-49,856 B | 1-5 | FIPS 205, thận trọng |
| XMSS/LMS | Dựa trên hash (có trạng thái) | 60 B | 2,500 B | khác nhau | Có trạng thái — tái sử dụng = phá |

### Cho chứng minh ZK (thay thế Halo 2)

| Hệ thống | Giả định | Kích thước chứng minh | Hậu lượng tử | Ghi chú |
|--------|-----------|-----------|-------------|-------|
| STARKs | Hàm băm (khả năng chống va chạm) | ~100-400 KB | **Có** | Được sử dụng bởi StarkNet |
| Plonky3 | FRI (cam kết đa thức dựa trên hash) | ~50-200 KB | **Có** | Đang phát triển tích cực |
| Halo 2 (hiện tại) | ECDLP trên đường cong Pasta | ~5 KB | **Không** | Hệ thống Orchard hiện tại |
| Lattice SNARKs | MLWE | Nghiên cứu | **Có** | Chưa sẵn sàng cho sản xuất |

### Hệ sinh thái Rust crate

| Crate | Nguồn | FIPS 203 | Đã xác minh | Ghi chú |
|-------|--------|----------|----------|-------|
| `libcrux-ml-kem` | Cryspen | Có | Xác minh chính thức (hax/F*) | Đảm bảo cao nhất |
| `ml-kem` | RustCrypto | Có | Thời gian hằng số, chưa kiểm toán | Tương thích hệ sinh thái |
| `fips203` | integritychain | Có | Thời gian hằng số | Rust thuần, no_std |

## Tóm tắt

```text
┌─────────────────────────────────────────────────────────────────────┐
│  TÓM TẮT MỐI ĐE DỌA LƯỢNG TỬ CHO GROVEDB + ORCHARD                  │
│                                                                     │
│  AN TOÀN THEO GIẢ ĐỊNH HIỆN TẠI (dựa trên hàm băm):                 │
│    ✓ Cây Blake3 Merk, MMR, BulkAppendTree                           │
│    ✓ BLAKE2b KDF, PRF^expand                                        │
│    ✓ Mã hóa đối xứng ChaCha20-Poly1305                              │
│    ✓ Tất cả chuỗi xác thực chứng minh GroveDB                       │
│                                                                     │
│  SỬA TRƯỚC KHI LƯU TRỮ DỮ LIỆU (HNDL hồi tố):                       │
│    ✗ Mã hóa ghi chú (thỏa thuận khóa ECDH) → KEM lai                │
│      bị lộ: mọi tài khoản có một địa chỉ đã biết                    │
│      không bị lộ: cam kết giá trị, out_ciphertext                   │
│                                                                     │
│  SỬA TRƯỚC KHI MÁY TÍNH LƯỢNG TỬ XUẤT HIỆN (chỉ thời gian thực):    │
│    ~ Ủy quyền chi tiêu → ML-DSA / SLH-DSA                           │
│    ~ Chứng minh ZK → STARKs / Plonky3                               │
│    ~ Sinsemilla → cây Merkle dựa trên hàm băm                       │
│    ~ Ràng buộc cam kết giá trị → cùng với hệ thống chứng minh       │
│                                                                     │
│  LỊCH TRÌNH KHUYẾN NGHỊ:                                            │
│    2026-2028: Thiết kế khả năng nâng cấp, phiên bản định dạng       │
│    2028-2030: Triển khai KEM lai bắt buộc cho mã hóa ghi chú        │
│               với khóa ML-KEM cho mỗi đối tác và thẻ                │
│    2035+: Di chuyển chữ ký và hệ thống chứng minh nếu cần           │
└─────────────────────────────────────────────────────────────────────┘
```

---
