package com.payim.pay.api;

import com.payim.pay.account.IdempotencyConflictException;
import com.payim.pay.account.InsufficientBalanceException;
import com.payim.pay.account.InvalidAmountException;
import com.payim.pay.account.LedgerException;
import com.payim.pay.binding.OrderBindingException;
import com.payim.pay.redpacket.RedPacketException;
import com.payim.pay.transfer.TransferException;
import org.springframework.http.HttpStatus;
import org.springframework.http.ResponseEntity;
import org.springframework.http.converter.HttpMessageNotReadableException;
import org.springframework.web.bind.MethodArgumentNotValidException;
import org.springframework.web.bind.MissingRequestHeaderException;
import org.springframework.web.bind.annotation.ExceptionHandler;
import org.springframework.web.bind.annotation.RestControllerAdvice;
import org.springframework.web.method.annotation.MethodArgumentTypeMismatchException;

@RestControllerAdvice
public class GlobalExceptionHandler {

  @ExceptionHandler(LedgerException.class)
  ResponseEntity<ApiError> ledger(LedgerException e) {
    HttpStatus s =
        switch (e) {
          case InvalidAmountException x -> HttpStatus.BAD_REQUEST;
          case InsufficientBalanceException x -> HttpStatus.UNPROCESSABLE_ENTITY;
          case IdempotencyConflictException x -> HttpStatus.CONFLICT;
          default -> HttpStatus.SERVICE_UNAVAILABLE;
        };
    return ResponseEntity.status(s).body(new ApiError(e.code(), e.getMessage()));
  }

  @ExceptionHandler(OrderBindingException.class)
  ResponseEntity<ApiError> orderBinding(OrderBindingException e) {
    return ResponseEntity.status(e.status()).body(new ApiError(e.code(), e.getMessage()));
  }

  @ExceptionHandler(TransferException.class)
  ResponseEntity<ApiError> transfer(TransferException e) {
    HttpStatus s =
        switch (e.code()) {
          case "NOT_FOUND" -> HttpStatus.NOT_FOUND;
          case "FORBIDDEN" -> HttpStatus.FORBIDDEN;
          case "INVALID_STATE" -> HttpStatus.CONFLICT;
          default -> HttpStatus.BAD_REQUEST;
        };
    return ResponseEntity.status(s).body(new ApiError(e.code(), e.getMessage()));
  }

  @ExceptionHandler(RedPacketException.class)
  ResponseEntity<ApiError> redPacket(RedPacketException e) {
    HttpStatus s =
        switch (e.code()) {
          case INVALID_ARGUMENT -> HttpStatus.BAD_REQUEST;
          case NOT_FOUND -> HttpStatus.NOT_FOUND;
          case FORBIDDEN -> HttpStatus.FORBIDDEN;
          case INSUFFICIENT_FUNDS -> HttpStatus.UNPROCESSABLE_ENTITY;
          case EMPTY, NOT_CLAIMABLE, ILLEGAL_TRANSITION, IDEMPOTENCY_CONFLICT ->
              HttpStatus.CONFLICT;
          case UPSTREAM_UNAVAILABLE -> HttpStatus.SERVICE_UNAVAILABLE;
        };
    return ResponseEntity.status(s).body(new ApiError(e.code().name(), e.getMessage()));
  }

  @ExceptionHandler({
    MethodArgumentNotValidException.class,
    HttpMessageNotReadableException.class,
    MissingRequestHeaderException.class,
    MethodArgumentTypeMismatchException.class
  })
  ResponseEntity<ApiError> badRequest(Exception e) {
    return ResponseEntity.badRequest().body(new ApiError("BAD_REQUEST", "invalid request"));
  }
}
